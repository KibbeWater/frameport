//! Optional client for the Modrinth catalog.
//!
//! It sends the search text or IDs, the Minecraft version and the user agent
//! `frameport/<version>`. Nothing else in Frameport needs the network.

use crate::{
    Limits,
    archive::MAX_TEXT_BYTES,
    import::import,
    objects::{ObjectStore, too_large},
};
use frameport_core::{
    Error, ErrorCode, Result, Stage,
    api::{CatalogProject, ImportKind, ImportResult},
    paths,
    profile::{AssetRef, ContentSource, ModEntry},
};
use reqwest::{Client, Response, StatusCode, Url, header, redirect};
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest as _, Sha512};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::Write,
    sync::Arc,
    time::Duration,
};

const DEFAULT_API: &str = "https://api.modrinth.com/v2/";
const FILE_HOST: &str = "cdn.modrinth.com";
/// Projects in one resolved set. Real mods need a handful.
const MAX_PROJECTS: usize = 200;

pub struct Modrinth {
    http: Client,
    base: Url,
}

/// One release, pinned by ID and SHA-512.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub project_id: String,
    pub version_id: String,
    pub version: String,
    pub title: String,
    /// SPDX ID or a `LicenseRef-` name.
    pub license: Option<String>,
    pub filename: String,
    pub size: u64,
    pub sha512: String,
    url: Url,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// The requested release first, then everything it requires.
    pub releases: Vec<Release>,
    pub warnings: Vec<String>,
}

/// Whether a project's licence lets one person hand its files to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Redistribution {
    /// A standard licence that allows it. Its notice has to stay with the file.
    Permitted,
    /// Custom, restrictive or missing. Each machine should download its own copy.
    CheckLicense,
}

pub fn redistribution(license: Option<&str>) -> Redistribution {
    const OPEN: &[&str] = &[
        "0BSD",
        "AFL-",
        "AGPL-",
        "Apache-",
        "Artistic-",
        "BlueOak-",
        "BSD-",
        "BSL-1.0",
        "CC-BY-",
        "CC0-",
        "CECILL-",
        "EPL-",
        "EUPL-",
        "GPL-",
        "ISC",
        "LGPL-",
        "MIT",
        "MPL-",
        "OSL-",
        "Unlicense",
        "WTFPL",
        "Zlib",
    ];
    match license {
        Some(id) if !id.contains("-NC") && OPEN.iter().any(|open| id.starts_with(open)) => {
            Redistribution::Permitted
        }
        _ => Redistribution::CheckLicense,
    }
}

#[derive(Deserialize)]
struct SearchResults {
    hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    project_id: String,
    title: String,
    #[serde(default)]
    description: String,
    license: Option<String>,
    #[serde(default)]
    downloads: u64,
}

#[derive(Deserialize)]
struct Project {
    id: String,
    title: String,
    license: Option<License>,
}

#[derive(Deserialize)]
struct License {
    id: String,
}

#[derive(Clone, Deserialize)]
struct ApiVersion {
    id: String,
    project_id: String,
    version_number: String,
    version_type: String,
    date_published: String,
    #[serde(default)]
    game_versions: Vec<String>,
    #[serde(default)]
    loaders: Vec<String>,
    #[serde(default)]
    dependencies: Vec<Dependency>,
    files: Vec<ApiFile>,
}

#[derive(Clone, Deserialize)]
struct Dependency {
    version_id: Option<String>,
    project_id: Option<String>,
    file_name: Option<String>,
    dependency_type: String,
}

#[derive(Clone, Deserialize)]
struct ApiFile {
    url: String,
    filename: String,
    #[serde(default)]
    primary: bool,
    size: u64,
    hashes: BTreeMap<String, String>,
}

fn catalog_error(code: ErrorCode, message: impl Into<String>) -> Error {
    Error::new(code, Stage::Request, message)
}

/// The project type and loader Modrinth files a kind of content under.
fn category(kind: ImportKind) -> (&'static str, &'static str) {
    match kind {
        ImportKind::Mod => ("mod", "fabric"),
        ImportKind::Shader => ("shader", "iris"),
        ImportKind::ResourcePack => ("resourcepack", "minecraft"),
    }
}

impl Modrinth {
    /// `base` replaces the public API, for tests or a mirror. It must end in `/`.
    pub fn new(base: Option<&str>) -> Result<Self> {
        let base = Url::parse(base.unwrap_or(DEFAULT_API))
            .ok()
            .filter(|u| u.path().ends_with('/') && u.has_host())
            .ok_or_else(|| Error::invalid("The catalog address must be a URL that ends in '/'."))?;
        let http = Client::builder()
            .user_agent(concat!("frameport/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            // A redirect could lead to a host nobody agreed to contact.
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|_| Error::internal("The network client could not start."))?;
        Ok(Self { http, base })
    }

    pub async fn search(
        &self,
        query: &str,
        kind: ImportKind,
        minecraft: &str,
    ) -> Result<Vec<CatalogProject>> {
        let (project_type, loader) = category(kind);
        let mut facets =
            vec![vec![format!("project_type:{project_type}")], vec![format!("versions:{minecraft}")]];
        if kind != ImportKind::ResourcePack {
            facets.push(vec![format!("categories:{loader}")]);
        }
        let facets = serde_json::to_string(&facets).expect("strings serialize");
        let found: SearchResults =
            self.get(&["search"], &[("query", query), ("facets", &facets), ("limit", "30")]).await?;
        Ok(found
            .hits
            .into_iter()
            .map(|h| CatalogProject {
                project_id: h.project_id,
                title: h.title,
                description: h.description,
                license: h.license,
                downloads: h.downloads,
            })
            .collect())
    }

    /// Pins a mod and everything it requires. Without `version_id` the newest
    /// suitable release is chosen, preferring stable ones.
    pub async fn resolve(
        &self,
        project: &str,
        version_id: Option<&str>,
        minecraft: &str,
    ) -> Result<Resolved> {
        let root = self.choose(project, version_id, minecraft, ImportKind::Mod).await?;
        let mut pins = HashMap::new();
        let (chosen, warnings) = loop {
            // Every round adds a pin for another project, so this ends.
            if let Some(done) = self.collect(root.clone(), minecraft, &mut pins).await? {
                break done;
            }
        };

        let ids: Vec<&str> = chosen.iter().map(|v| v.project_id.as_str()).collect();
        let ids = serde_json::to_string(&ids).expect("strings serialize");
        let projects: Vec<Project> = self.get(&["projects"], &[("ids", &ids)]).await?;
        let mut projects: HashMap<String, Project> =
            projects.into_iter().map(|p| (p.id.clone(), p)).collect();
        let releases = chosen
            .into_iter()
            .map(|v| {
                let project = projects.remove(&v.project_id);
                self.release(v, project)
            })
            .collect::<Result<_>>()?;
        Ok(Resolved { releases, warnings })
    }

    async fn choose(
        &self,
        project: &str,
        version_id: Option<&str>,
        minecraft: &str,
        kind: ImportKind,
    ) -> Result<ApiVersion> {
        let version = match version_id {
            Some(id) => {
                let version = self.version(id).await?;
                // The project may be given as a slug, so ask rather than compare.
                if version.project_id != project
                    && self.get::<Project>(&["project", project], &[]).await?.id != version.project_id
                {
                    return Err(Error::invalid("That release belongs to a different project."));
                }
                version
            }
            None => self.newest(project, minecraft, kind).await?,
        };
        check_supports(&version, minecraft, kind)?;
        Ok(version)
    }

    /// Follows requirements from `root`. `None` means a release that had been
    /// chosen freely turned out to be pinned elsewhere. The pin is recorded and
    /// the caller starts over.
    async fn collect(
        &self,
        root: ApiVersion,
        minecraft: &str,
        pins: &mut HashMap<String, String>,
    ) -> Result<Option<(Vec<ApiVersion>, Vec<String>)>> {
        let mut warnings = Vec::new();
        let mut chosen: Vec<ApiVersion> = Vec::new();
        let mut incompatible = Vec::new();
        let mut queue = VecDeque::new();
        let mut next = Some(root);
        while let Some(version) = next.take() {
            let from = &version.project_id;
            for dependency in &version.dependencies {
                match dependency.dependency_type.as_str() {
                    "required" => queue.push_back((from.clone(), dependency.clone())),
                    "incompatible" => incompatible.push((from.clone(), dependency.clone())),
                    _ => {}
                }
            }
            chosen.push(version);
            if chosen.len() > MAX_PROJECTS {
                return Err(catalog_error(ErrorCode::LimitExceeded, "The project requires too many others."));
            }

            while let Some((from, wanted)) = queue.pop_front() {
                let found = match (&wanted.project_id, &wanted.version_id) {
                    (Some(project), _) if chosen.iter().any(|c| c.project_id == *project) => None,
                    (_, Some(id)) => Some(self.version(id).await?),
                    (Some(project), None) => Some(match pins.get(project) {
                        Some(id) => self.version(id).await?,
                        None => self.newest(project, minecraft, ImportKind::Mod).await?,
                    }),
                    (None, None) => {
                        let file = wanted.file_name.as_deref().unwrap_or("a file");
                        warnings.push(format!(
                            "{from} also needs {file}, which is not on Modrinth. Import it yourself."
                        ));
                        continue;
                    }
                };
                let project = found.as_ref().map(|f| &f.project_id).or(wanted.project_id.as_ref());
                let have = chosen.iter().position(|c| Some(&c.project_id) == project);
                if let Some(have) = have {
                    let kept = &chosen[have];
                    if let Some(id) = wanted.version_id.filter(|id| *id != kept.id) {
                        // The root was asked for, and the first pin stands.
                        if have > 0 && !pins.contains_key(&kept.project_id) {
                            pins.insert(kept.project_id.clone(), id);
                            return Ok(None);
                        }
                        warnings.push(format!(
                            "{from} asks for another release of {}. {} was kept.",
                            kept.project_id, kept.version_number
                        ));
                    }
                } else if let Some(found) = found {
                    check_supports(&found, minecraft, ImportKind::Mod)?;
                    if wanted.version_id.is_some() {
                        pins.entry(found.project_id.clone()).or_insert_with(|| found.id.clone());
                    }
                    next = Some(found);
                    break;
                }
            }
        }
        for (from, other) in incompatible {
            let clash = chosen.iter().find(|c| {
                other.project_id.as_ref() == Some(&c.project_id)
                    && other.version_id.as_ref().is_none_or(|v| *v == c.id)
            });
            if let Some(clash) = clash {
                warnings.push(format!("{from} is marked as incompatible with {}.", clash.project_id));
            }
        }
        Ok(Some((chosen, warnings)))
    }

    /// Resolves a mod with its dependencies and downloads all of them.
    pub async fn install_mod(
        &self,
        project: &str,
        version_id: Option<&str>,
        minecraft: &str,
        store: Arc<dyn ObjectStore>,
        limits: &Limits,
    ) -> Result<(Vec<ModEntry>, Vec<String>)> {
        let resolved = self.resolve(project, version_id, minecraft).await?;
        let mut warnings = resolved.warnings;
        let mut mods = Vec::new();
        for release in &resolved.releases {
            if let ImportResult::Mod { entry, warnings: more } =
                self.download(release, ImportKind::Mod, store.clone(), limits).await?
            {
                mods.push(entry);
                warnings.extend(more);
            }
        }
        Ok((mods, warnings))
    }

    /// Downloads one shader or resource pack. What it requires could be of any
    /// kind, so that is only reported.
    pub async fn install_pack(
        &self,
        project: &str,
        version_id: Option<&str>,
        minecraft: &str,
        kind: ImportKind,
        store: Arc<dyn ObjectStore>,
        limits: &Limits,
    ) -> Result<ImportResult> {
        if kind == ImportKind::Mod {
            return Err(Error::invalid("Mods are resolved with `catalog.resolve`."));
        }
        let version = self.choose(project, version_id, minecraft, kind).await?;
        let from = &version.project_id;
        let needs = version.dependencies.iter().filter(|d| d.dependency_type == "required").map(|d| {
            let what = d.project_id.as_deref().or(d.file_name.as_deref()).unwrap_or("another file");
            format!("{from} also needs {what}. Add it yourself.")
        });
        let needs: Vec<String> = needs.collect();
        let mut result = self.download(&self.release(version, None)?, kind, store, limits).await?;
        if let ImportResult::Pack { warnings, .. } = &mut result {
            warnings.extend(needs);
        }
        Ok(result)
    }

    /// Downloads a release, checks its SHA-512 and imports it like a local
    /// file, which records its BLAKE3 digest.
    pub async fn download(
        &self,
        release: &Release,
        kind: ImportKind,
        store: Arc<dyn ObjectStore>,
        limits: &Limits,
    ) -> Result<ImportResult> {
        if release.size > limits.max_file_bytes {
            return Err(too_large(&format!("'{}'", release.filename), limits.max_file_bytes));
        }
        let changed = || {
            Error::new(
                ErrorCode::DigestMismatch,
                Stage::Transfer,
                format!(
                    "The download of '{}' does not match Modrinth's checksum. Try again.",
                    release.filename
                ),
            )
        };
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(&release.filename);
        let mut file = std::fs::File::create_new(&path)?;
        let mut response = check_status(self.http.get(release.url.clone()).send().await.map_err(offline)?)?;
        let mut hasher = Sha512::new();
        let mut received = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(offline)? {
            received += chunk.len() as u64;
            if received > release.size {
                return Err(changed());
            }
            hasher.update(&chunk);
            file.write_all(&chunk)?;
        }
        drop(file);
        let sha512: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if received != release.size || sha512 != release.sha512 {
            return Err(changed());
        }

        let source = ContentSource::Modrinth {
            project_id: release.project_id.clone(),
            version_id: release.version_id.clone(),
        };
        let limits = limits.clone();
        // `dir` moves along so the file outlives the import.
        tokio::task::spawn_blocking(move || {
            let result = import(&path, kind, Some(source), store.as_ref(), &limits);
            drop(dir);
            result
        })
        .await
        .map_err(|_| Error::internal("The import stopped unexpectedly."))?
    }

    /// Downloads the exact file a profile refers to, so a worker can get it
    /// from Modrinth instead of from the controller.
    pub async fn fetch_asset(
        &self,
        asset: &AssetRef,
        kind: ImportKind,
        store: Arc<dyn ObjectStore>,
        limits: &Limits,
    ) -> Result<()> {
        let ContentSource::Modrinth { version_id, .. } = &asset.source else {
            return Err(Error::invalid(format!("'{}' does not come from Modrinth.", asset.filename)));
        };
        let release = self.release(self.version(version_id).await?, None)?;
        let stored = match self.download(&release, kind, store, limits).await? {
            ImportResult::Mod { entry, .. } => entry.asset.digest,
            ImportResult::Pack { content, .. } => crate::objects::pack_digest(&content),
        };
        if stored != asset.digest {
            return Err(Error::new(
                ErrorCode::DigestMismatch,
                Stage::Transfer,
                format!("Modrinth's '{}' is not the file the profile uses.", asset.filename),
            )
            .retryable(false));
        }
        Ok(())
    }

    async fn version(&self, id: &str) -> Result<ApiVersion> {
        self.get(&["version", id], &[]).await
    }

    async fn newest(&self, project: &str, minecraft: &str, kind: ImportKind) -> Result<ApiVersion> {
        let quoted = |value: &str| serde_json::to_string(&[value]).expect("strings serialize");
        let (_, loader) = category(kind);
        let versions: Vec<ApiVersion> = self
            .get(
                &["project", project, "version"],
                &[
                    ("loaders", &quoted(loader)),
                    ("game_versions", &quoted(minecraft)),
                    ("include_changelog", "false"),
                ],
            )
            .await?;
        // RFC 3339 in UTC, so text order is time order.
        versions
            .into_iter()
            .max_by_key(|v| (v.version_type == "release", v.date_published.clone()))
            .ok_or_else(|| {
                catalog_error(
                    ErrorCode::NotFound,
                    format!("Modrinth has no release of '{project}' for Minecraft {minecraft}."),
                )
            })
    }

    fn release(&self, version: ApiVersion, project: Option<Project>) -> Result<Release> {
        let unusable = |why: &str| {
            catalog_error(
                ErrorCode::InvalidInput,
                format!("Modrinth's entry for {} {why}.", version.project_id),
            )
        };
        let file = version.files.iter().find(|f| f.primary).or(version.files.first());
        let file = file.ok_or_else(|| unusable("has no file"))?;
        paths::check_file_name(&file.filename)?;
        let url = Url::parse(&file.url).map_err(|_| unusable("has a bad download address"))?;
        let from_api = url.origin() == self.base.origin();
        if !from_api && !(url.scheme() == "https" && url.host_str() == Some(FILE_HOST)) {
            return Err(unusable("points to an unknown download host"));
        }
        let sha512 = file
            .hashes
            .get("sha512")
            .map(|h| h.to_ascii_lowercase())
            .filter(|h| h.len() == 128)
            .ok_or_else(|| unusable("has no SHA-512 checksum"))?;
        let (title, license) = match project {
            Some(p) => (p.title, p.license.map(|l| l.id)),
            None => (version.project_id.clone(), None),
        };
        Ok(Release {
            filename: file.filename.clone(),
            size: file.size,
            sha512,
            url,
            title,
            license,
            project_id: version.project_id,
            version_id: version.id,
            version: version.version_number,
        })
    }

    async fn get<T: DeserializeOwned>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<T> {
        let mut url = self.base.clone();
        // Pushing segments escapes them, so an ID cannot change the endpoint.
        url.path_segments_mut().expect("the base has a host").pop_if_empty().extend(path);
        let response = self.http.get(url).query(query).send().await.map_err(offline)?;
        let mut response = check_status(response)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(offline)? {
            body.extend_from_slice(&chunk);
            if body.len() as u64 > MAX_TEXT_BYTES * 4 {
                return Err(catalog_error(ErrorCode::LimitExceeded, "Modrinth's answer is too large."));
            }
        }
        serde_json::from_slice(&body).map_err(|_| {
            catalog_error(ErrorCode::ProtocolMismatch, "Modrinth's answer could not be understood.")
        })
    }
}

fn check_supports(version: &ApiVersion, minecraft: &str, kind: ImportKind) -> Result<()> {
    let (_, loader) = category(kind);
    let name = format!("{} {}", version.project_id, version.version_number);
    if !version.loaders.iter().any(|l| l == loader) {
        let wanted = match kind {
            ImportKind::Mod => "a Fabric mod",
            ImportKind::Shader => "a shader pack for Iris",
            ImportKind::ResourcePack => "a resource pack",
        };
        return Err(catalog_error(ErrorCode::ProfileMismatch, format!("{name} is not {wanted}."))
            .versions(loader, version.loaders.join(", ")));
    }
    if !version.game_versions.iter().any(|v| v == minecraft) {
        return Err(catalog_error(
            ErrorCode::ProfileMismatch,
            format!("{name} does not support Minecraft {minecraft}."),
        )
        .versions(minecraft, version.game_versions.join(", ")));
    }
    Ok(())
}

fn offline(e: reqwest::Error) -> Error {
    let (code, message) = if e.is_timeout() {
        (ErrorCode::Timeout, "Modrinth took too long to answer. Try again later.")
    } else {
        (
            ErrorCode::TransferInterrupted,
            "Modrinth could not be reached. Check the internet connection. Profiles you already have keep working.",
        )
    };
    catalog_error(code, message)
        .with_details(serde_json::json!({ "service": "modrinth", "reason": "offline" }))
}

fn check_status(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == StatusCode::NOT_FOUND {
        return Err(catalog_error(
            ErrorCode::NotFound,
            "Modrinth does not have that project, release or file.",
        ));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        let seconds = ["x-ratelimit-reset", header::RETRY_AFTER.as_str()]
            .iter()
            .find_map(|name| response.headers().get(*name)?.to_str().ok()?.parse::<u64>().ok())
            .unwrap_or(60);
        return Err(catalog_error(
            ErrorCode::TransferInterrupted,
            format!("Modrinth's request limit is reached. Try again in {seconds} seconds."),
        )
        .with_details(
            serde_json::json!({ "service": "modrinth", "reason": "rate_limited", "retry_after_seconds": seconds }),
        ));
    }
    let details = serde_json::json!({ "service": "modrinth", "reason": "http", "status": status.as_u16() });
    Err(if status.is_server_error() {
        catalog_error(ErrorCode::TransferInterrupted, "Modrinth has a problem right now. Try again later.")
    } else {
        catalog_error(
            ErrorCode::InvalidInput,
            format!("Modrinth refused the request (HTTP {}).", status.as_u16()),
        )
    }
    .with_details(details))
}

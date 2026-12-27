use crate::*;
use frameport_core::profile::ContentSource;
use frameport_profiles::modrinth::{Modrinth, Redistribution, redistribution};
use sha2::{Digest as _, Sha512};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type Routes = HashMap<String, (u16, &'static str, Vec<u8>)>;

/// Serves fixed answers on the loopback interface and records requests.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(routes: impl FnOnce(&str) -> Routes) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v2/", listener.local_addr().unwrap());
        let routes = Arc::new(routes(&base));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (routes, log) = (routes.clone(), log.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        match socket.read_u8().await {
                            Ok(byte) => request.push(byte),
                            Err(_) => return,
                        }
                    }
                    let request = String::from_utf8(request).unwrap();
                    let path = request.split(' ').nth(1).unwrap().split('?').next().unwrap().to_owned();
                    log.lock().unwrap().push(request);
                    let missing = (404, "", Vec::new());
                    let (status, headers, body) = routes.get(&path).unwrap_or(&missing);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                });
            }
        });
        Self { base, requests }
    }
    fn client(&self) -> Modrinth {
        Modrinth::new(Some(&self.base)).unwrap()
    }
    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

struct Entry<'a> {
    project: &'a str,
    id: &'a str,
    number: &'a str,
    kind: &'a str,
    date: &'a str,
    games: &'a str,
    dependencies: &'a str,
    data: &'a [u8],
}

impl Entry<'_> {
    fn json(&self, base: &str) -> String {
        let sha: String = Sha512::digest(self.data).iter().map(|b| format!("{b:02x}")).collect();
        let Entry { project, id, number, kind, date, games, dependencies, data } = self;
        let size = data.len();
        format!(
            r#"{{"id":"{id}","project_id":"{project}","version_number":"{number}","version_type":"{kind}",
            "date_published":"{date}","game_versions":[{games}],"loaders":["fabric"],"dependencies":[{dependencies}],
            "files":[{{"url":"{base}files/{id}.jar","filename":"{project}-{number}.jar","primary":true,
            "size":{size},"hashes":{{"sha512":"{sha}","sha1":"x"}}}}]}}"#
        )
    }
}

fn catalog(base: &str) -> Routes {
    let (top, lib, lib_new) = (jar("top", "1.0", ""), jar("lib", "1.0", ""), jar("lib", "2.0", ""));
    let other = jar("other", "5", "");
    let entry = |project, id, number, kind, date, dependencies, data| Entry {
        project,
        id,
        number,
        kind,
        date,
        games: r#""26.3""#,
        dependencies,
        data,
    };
    let top_needs = r#"{"version_id":null,"project_id":"LIB","file_name":null,"dependency_type":"required"},
        {"version_id":null,"project_id":"OTHER","file_name":null,"dependency_type":"required"},
        {"version_id":null,"project_id":"MISSING","file_name":null,"dependency_type":"optional"}"#;
    let other_needs =
        r#"{"version_id":"lib1","project_id":"LIB","file_name":null,"dependency_type":"required"}"#;
    let top_old = entry("TOP", "top0", "0.9", "release", "2026-01-01T00:00:00Z", "", &top).json(base);
    let top_now = entry("TOP", "top1", "1.0", "release", "2026-02-01T00:00:00Z", top_needs, &top).json(base);
    let top_beta = entry("TOP", "top2", "1.1", "beta", "2026-03-01T00:00:00Z", "", &top).json(base);
    let lib_1 = entry("LIB", "lib1", "1.0", "release", "2026-01-01T00:00:00Z", "", &lib).json(base);
    let lib_2 = entry("LIB", "lib2", "2.0", "release", "2026-02-01T00:00:00Z", "", &lib_new).json(base);
    let other_1 =
        entry("OTHER", "oth1", "5", "release", "2026-02-01T00:00:00Z", other_needs, &other).json(base);
    let old = Entry { games: r#""1.20""#, ..entry("TOP", "old", "0.1", "release", "", "", &top) }.json(base);
    let elsewhere = top_old.replace(&format!("{base}files/top0.jar"), "https://files.example.com/top0.jar");
    let projects = r#"[{"id":"TOP","title":"Top","license":{"id":"MIT","name":"","url":null}},
        {"id":"LIB","title":"Lib","license":{"id":"LicenseRef-Custom","name":"","url":null}},
        {"id":"OTHER","title":"Other","license":null}]"#;
    // Packs use the same shape with another loader and a ZIP.
    let pack = |project, id, dependencies, data, loader| {
        entry(project, id, "1.0", "release", "2026-01-01T00:00:00Z", dependencies, data)
            .json(base)
            .replace("fabric", loader)
            .replace(".jar", ".zip")
    };
    let glow_needs = r#"{"version_id":null,"project_id":"LIB","file_name":null,"dependency_type":"required"},
        {"version_id":null,"project_id":null,"file_name":"extra.zip","dependency_type":"required"},
        {"version_id":null,"project_id":"TOP","file_name":null,"dependency_type":"optional"}"#;
    let shader = zip(&[("shaders/shaders.properties", b"")]);
    let resources = zip(&[("pack.mcmeta", br#"{"pack":{"description":"","min_format":1,"max_format":99}}"#)]);
    let glow = pack("GLOW", "glow1", "", &shader, r#"iris","optifine"#);
    let glow_old = pack("GLOW", "glow0", "", &shader, "optifine");
    let stones = pack("STONES", "stones1", glow_needs, &resources, "minecraft");
    let search = r#"{"hits":[{"project_id":"TOP","title":"Top","description":"Demo","license":"MIT","downloads":7}],
        "offset":0,"limit":30,"total_hits":1}"#;
    let ok = |text: String| (200, "", text.into_bytes());
    [
        ("search", ok(search.into())),
        ("projects", ok(projects.into())),
        ("project/TOP/version", ok(format!("[{top_beta},{top_old},{top_now}]"))),
        ("project/LIB/version", ok(format!("[{lib_2},{lib_1}]"))),
        ("project/OTHER/version", ok(format!("[{other_1}]"))),
        ("project/NONE/version", ok("[]".into())),
        ("version/lib1", ok(lib_1)),
        ("version/top1", ok(top_now)),
        ("version/old", ok(old)),
        ("version/top0", ok(elsewhere)),
        ("version/busy", (429, "x-ratelimit-reset: 17\r\n", vec![])),
        ("version/down", (503, "", vec![])),
        ("version/moved", (302, "location: http://example.invalid/\r\n", vec![])),
        ("version/odd", ok("<html>".into())),
        ("project/GLOW/version", ok(format!("[{glow}]"))),
        ("version/glow0", ok(glow_old)),
        ("version/stones1", ok(stones)),
        ("files/glow1.zip", (200, "", shader)),
        ("files/stones1.zip", (200, "", resources)),
        ("files/top1.jar", (200, "", top)),
        ("files/lib1.jar", (200, "", lib)),
        ("files/oth1.jar", (200, "", other)),
        // Same length as promised, different bytes.
        ("files/lib2.jar", (200, "", vec![0; lib_new.len()])),
    ]
    .into_iter()
    .map(|(path, answer)| (format!("/v2/{path}"), answer))
    .collect()
}

#[tokio::test]
async fn search_sends_only_what_it_needs() {
    let server = Server::start(catalog).await;
    let found = server.client().search("shiny & new", ImportKind::Shader, "26.3").await.unwrap();
    assert_eq!((found[0].title.as_str(), found[0].downloads), ("Top", 7));
    let request = server.requests().remove(0);
    let target = request.lines().next().unwrap();
    assert!(target.contains("query=shiny+%26+new") && target.contains("project_type%3Ashader"), "{target}");
    assert!(target.contains("versions%3A26.3") && target.contains("categories%3Airis"), "{target}");
    let agent = request.lines().find(|l| l.to_lowercase().starts_with("user-agent:")).unwrap();
    assert_eq!(agent.split_once(": ").unwrap().1, concat!("frameport/", env!("CARGO_PKG_VERSION")));
}

#[tokio::test]
async fn installs_a_mod_with_its_dependencies() {
    let server = Server::start(catalog).await;
    let store = Arc::new(DirStore::new());
    let (mods, warnings) =
        server.client().install_mod("TOP", None, "26.3", store.clone(), &Limits::default()).await.unwrap();
    // The stable release wins over the newer beta, and OTHER's pinned LIB wins
    // over the newest one that TOP alone would get.
    let summary: Vec<_> = mods.iter().map(|m| (m.id.as_str(), m.version.as_str())).collect();
    assert_eq!(summary, [("top", "1.0"), ("lib", "1.0"), ("other", "5")]);
    assert_eq!(warnings, [] as [&str; 0]);
    let asset = &mods[0].asset;
    assert_eq!(asset.source, ContentSource::Modrinth { project_id: "TOP".into(), version_id: "top1".into() });
    assert_eq!(Digest::of(&fs::read(store.path(&asset.digest).unwrap()).unwrap()), asset.digest);

    let again = Arc::new(DirStore::new());
    let client = server.client();
    client.fetch_asset(asset, ImportKind::Mod, again.clone(), &Limits::default()).await.unwrap();
    assert_eq!(again.count(), 1);
    let mut wrong = asset.clone();
    wrong.digest = Digest::of(b"x");
    let e = client.fetch_asset(&wrong, ImportKind::Mod, again, &Limits::default()).await.unwrap_err();
    assert_eq!((e.code, e.retryable), (ErrorCode::DigestMismatch, false));
}

#[tokio::test]
async fn installs_shaders_and_resource_packs() {
    let server = Server::start(catalog).await;
    let client = server.client();
    let store = Arc::new(DirStore::new());
    let install = async |project: &str, version, kind| {
        client.install_pack(project, version, "26.3", kind, store.clone(), &Limits::default()).await
    };
    for (project, id, version, kind, needs) in [
        ("GLOW", "glow1", None, ImportKind::Shader, &[][..]),
        (
            "STONES",
            "stones1",
            Some("stones1"),
            ImportKind::ResourcePack,
            &["STONES also needs LIB. Add it yourself.", "STONES also needs extra.zip. Add it yourself."],
        ),
    ] {
        let ImportResult::Pack { content: PackContent::Zip { asset }, warnings, .. } =
            install(project, version, kind).await.unwrap()
        else {
            panic!("{project} is a ZIP");
        };
        assert_eq!(
            (asset.filename, warnings),
            (format!("{project}-1.0.zip"), needs.iter().map(|n| n.to_string()).collect())
        );
        let source = ContentSource::Modrinth { project_id: project.into(), version_id: id.into() };
        assert_eq!(asset.source, source);
        assert!(store.path(&asset.digest).is_ok());
    }
    assert_eq!(store.count(), 2);
    let requests = server.requests();
    let query = requests.iter().find(|r| r.contains("project/GLOW/version")).unwrap();
    assert!(query.contains("loaders=%5B%22iris%22%5D"), "{query}");

    let e = install("GLOW", Some("glow0"), ImportKind::Shader).await.unwrap_err();
    assert_eq!((e.code, e.available.as_deref()), (ErrorCode::ProfileMismatch, Some("optifine")));
    let e = install("STONES", Some("stones1"), ImportKind::Shader).await.unwrap_err();
    assert_eq!((e.code, e.available.as_deref()), (ErrorCode::ProfileMismatch, Some("minecraft")));
    let e = install("TOP", None, ImportKind::Mod).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidInput);
}

#[tokio::test]
async fn a_bad_download_is_not_stored() {
    let server = Server::start(catalog).await;
    let client = server.client();
    let resolved = client.resolve("LIB", None, "26.3").await.unwrap();
    let release = &resolved.releases[0];
    assert_eq!((release.version.as_str(), release.license.as_deref()), ("2.0", Some("LicenseRef-Custom")));
    let store = Arc::new(DirStore::new());
    let e = client.download(release, ImportKind::Mod, store.clone(), &Limits::default()).await.unwrap_err();
    assert_eq!((e.code, e.stage, store.count()), (ErrorCode::DigestMismatch, Stage::Transfer, 0));
}

#[tokio::test]
async fn problems_are_clear() {
    let server = Server::start(catalog).await;
    let client = server.client();
    let resolve = async |project: &str, version: Option<&str>| {
        client.resolve(project, version, "26.3").await.unwrap_err()
    };
    let busy = resolve("TOP", Some("busy")).await;
    assert!(busy.retryable && busy.message.contains("17 seconds"));
    assert_eq!(busy.details.unwrap()["reason"], "rate_limited");
    assert!(resolve("TOP", Some("down")).await.retryable);
    assert_eq!(resolve("TOP", Some("moved")).await.code, ErrorCode::InvalidInput);
    assert_eq!(resolve("TOP", Some("odd")).await.code, ErrorCode::ProtocolMismatch);
    assert_eq!(resolve("TOP", Some("none")).await.code, ErrorCode::NotFound);
    assert_eq!(resolve("NONE", None).await.code, ErrorCode::NotFound);
    let old = resolve("TOP", Some("old")).await;
    assert_eq!((old.code, old.available.as_deref()), (ErrorCode::ProfileMismatch, Some("1.20")));
    assert!(resolve("TOP", Some("top0")).await.message.contains("unknown download host"));
    // An ID cannot reach another endpoint.
    assert_eq!(resolve("TOP", Some("../search")).await.code, ErrorCode::NotFound);

    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let offline = Modrinth::new(Some(&format!("http://{closed}/"))).unwrap();
    let e = offline.search("x", ImportKind::Mod, "26.3").await.unwrap_err();
    assert!(e.retryable && e.message.contains("internet connection") && !e.message.contains("127.0.0.1"));
    assert!(Modrinth::new(Some("not a url")).is_err());
}

#[test]
fn licences() {
    for open in ["MIT", "LGPL-3.0-only", "Apache-2.0", "CC-BY-SA-4.0"] {
        assert_eq!(redistribution(Some(open)), Redistribution::Permitted);
    }
    for unclear in [Some("LicenseRef-Polyform-Shield-1.0.0"), Some("CC-BY-NC-4.0"), None] {
        assert_eq!(redistribution(unclear), Redistribution::CheckLicense);
    }
}

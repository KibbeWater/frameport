use super::widgets::{choice, dim, empty, op_button, op_error, page, row, rows, section, text, warning};
use crate::{
    app::{self, Store},
    format,
    model::{AppModel, Op, SearchResults},
};
use frameport_core::{
    api::{CatalogProject, ImportKind, ImportResult, Request},
    profile::ProfileRevision,
};
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, IntoElement, ParentElement, PathPromptOptions, Render,
    SharedString, Styled, Subscription, Window,
    assets::IconName,
    component::{
        Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
    },
    div,
};

pub struct Library {
    query: Option<(Entity<InputState>, Subscription)>,
    kind: ImportKind,
    _store: Subscription,
}

impl Library {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = app::store(cx);
        let kind = store.read(cx).model.search.as_ref().map_or(ImportKind::Mod, |s| s.kind);
        Self { query: None, kind, _store: cx.observe(&store, |_, _, cx| cx.notify()) }
    }

    fn query(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.query {
            return input.clone();
        }
        let last = app::store(cx).read(cx).model.search.as_ref().map(|s| s.query.clone()).unwrap_or_default();
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name or keyword").default_value(last));
        let enter = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.search(cx);
            }
        });
        self.query = Some((input.clone(), enter));
        input
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Some((input, _)) = &self.query else { return };
        let query = input.read(cx).value().trim().to_owned();
        let store = app::store(cx);
        // Results must fit the version the profile renders with.
        let Some(minecraft) = import_target(store.read(cx)).map(|p| p.spec.runtime.minecraft.clone()) else {
            return;
        };
        app::call(cx, Op::Search, Request::CatalogSearch { query, kind: self.kind, minecraft });
    }
}

/// The profile that imports go to: the selected one, or the first.
pub fn import_target(store: &Store) -> Option<&ProfileRevision> {
    let model = &store.model;
    store.profile.as_deref().and_then(|n| model.profile(n)).or(model.profiles.first())
}

fn kind_label(kind: ImportKind) -> &'static str {
    match kind {
        ImportKind::Mod => "Import mod…",
        ImportKind::Shader => "Import shader pack…",
        ImportKind::ResourcePack => "Import resource pack…",
    }
}

/// Picks a file and adds it to `profile`, or only to the library.
pub fn import_button(kind: ImportKind, profile: Option<String>, cx: &App) -> Button {
    let op = Op::Import(profile);
    let id = SharedString::from(kind_label(kind));
    op_button(id, kind_label(kind), &op, cx).outline().on_click(move |_, _, cx| {
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            // Packs may be folders. A mod is always one file.
            directories: kind != ImportKind::Mod,
            multiple: false,
            prompt: Some("Import".into()),
        });
        let op = op.clone();
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = choose.await else { return };
            let Some(path) = paths.first().and_then(|p| p.to_str()).map(str::to_owned) else { return };
            cx.update(|cx| app::call(cx, op, Request::AssetsImport { path, kind }));
        })
        .detach();
    })
}

fn result(
    project: &CatalogProject,
    kind: ImportKind,
    target: &ProfileRevision,
    model: &AppModel,
    cx: &App,
) -> AnyElement {
    let profile = target.spec.name.clone();
    let id = project.project_id.clone();
    let license = project.license.clone().unwrap_or_else(|| "license not stated".into());
    let about = format!("{} · {} downloads", license, thousands(project.downloads));
    let button = if kind == ImportKind::Mod {
        let op = Op::AddMod { project: id.clone(), profile: profile.clone() };
        let minecraft = target.spec.runtime.minecraft.clone();
        op_button(SharedString::from(format!("add-{id}")), "Add", &op, cx)
            .outline()
            .accessibility_label(format!("Add {} to {profile}", project.title))
            .on_click(move |_, _, cx| {
                let request = Request::CatalogResolve {
                    project_id: id.clone(),
                    version_id: None,
                    minecraft: minecraft.clone(),
                };
                app::call(cx, op.clone(), request);
            })
    } else {
        // The service resolves mods only. Packs are downloaded and imported.
        let place = if kind == ImportKind::Shader { "shader" } else { "resourcepack" };
        let url = format!("https://modrinth.com/{place}/{id}");
        Button::new(SharedString::from(format!("open-{id}")))
            .small()
            .outline()
            .label("Open on Modrinth")
            .accessibility_label(format!("Open {} on Modrinth", project.title))
            .on_click(move |_, _, cx| cx.open_url(&url))
    };
    let op = Op::AddMod { project: project.project_id.clone(), profile: target.spec.name.clone() };
    let line = row(project.title.clone(), format!("{} {about}", project.description), button, cx);
    div().w_full().child(line).children(op_error(&op, model, cx)).into_any_element()
}

fn thousands(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{} thousand", n / 1000),
        _ => {
            let millions = format!("{:.1}", n as f64 / 1e6);
            format!("{} million", millions.strip_suffix(".0").unwrap_or(&millions))
        }
    }
}

fn results(search: &SearchResults, target: &ProfileRevision, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let title = format!("Results for Minecraft {}", search.minecraft);
    if search.projects.is_empty() {
        return vec![empty(
            IconName::Search,
            "Nothing found",
            format!(
                "No project matches \"{}\" for Minecraft {}. Try a shorter word.",
                search.query, search.minecraft
            ),
            vec![],
            cx,
        )];
    }
    let hint = match search.kind {
        ImportKind::Mod => "Adding a mod pins its newest matching release and what it depends on.",
        _ => "Download the pack from its page, then import the file above.",
    };
    let items = search.projects.iter().map(|p| result(p, search.kind, target, model, cx)).collect();
    vec![section(title, Some(hint), vec![rows(items, cx)], cx)]
}

fn imported(model: &AppModel, cx: &App) -> Option<AnyElement> {
    let items: Vec<_> = model
        .imported
        .iter()
        .rev()
        .map(|(_, import)| {
            let (name, about, warnings) = match import {
                ImportResult::Mod { entry, warnings } => {
                    (format!("{} {}", entry.id, entry.version), format::bytes(entry.asset.size), warnings)
                }
                ImportResult::Pack { content, options, warnings, .. } => {
                    let size = format::bytes(format::pack_size(content));
                    let about = match options.len() {
                        0 => size,
                        n => format!("{size} · {}", format::count(n, "option", "options")),
                    };
                    (format::pack_name(content).to_owned(), about, warnings)
                }
            };
            let notes = warnings.iter().map(|w| warning(w.clone(), text(""), None, cx));
            div().w_full().child(row(name, about, dim("Imported", cx), cx)).children(notes).into_any_element()
        })
        .collect();
    (!items.is_empty()).then(|| section("Imported since the app started", None, vec![rows(items, cx)], cx))
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.query(window, cx);
        let this = cx.entity();
        let store = app::store(cx);
        let s = store.read(cx);
        let model = &s.model;
        let target = import_target(s);
        let name = target.map(|p| p.spec.name.clone());

        let mut import = vec![
            h_flex()
                .gap_2()
                .flex_wrap()
                .children(
                    [ImportKind::Mod, ImportKind::Shader, ImportKind::ResourcePack]
                        .map(|kind| import_button(kind, name.clone(), cx)),
                )
                .into_any_element(),
        ];
        import.extend(op_error(&Op::Import(name.clone()), model, cx));
        import.extend(op_error(&Op::SaveProfile, model, cx));
        let hint = "The original file is not changed. A copy is kept by its digest.";
        let mut body = vec![section("Import a file", Some(hint), import, cx)];

        let mut find = Vec::new();
        match target {
            None => find.push(dim("Create a profile first. Its Minecraft version decides what fits.", cx)),
            Some(target) => {
                let change = this.clone();
                let search = this.clone();
                let kinds = vec![
                    (ImportKind::Mod, "Mods".into()),
                    (ImportKind::Shader, "Shader packs".into()),
                    (ImportKind::ResourcePack, "Resource packs".into()),
                ];
                find.push(
                    h_flex()
                        .gap_2()
                        .child(choice("kind", "Search for", &self.kind, kinds, move |kind, _, cx| {
                            change.update(cx, |this, cx| {
                                this.kind = kind;
                                cx.notify();
                            });
                        }))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&input).id("query").small().aria_label("Search Modrinth")),
                        )
                        .child(
                            op_button("search", "Search", &Op::Search, cx)
                                .primary()
                                .icon(IconName::Search)
                                .on_click(move |_, _, cx| search.update(cx, |this, cx| this.search(cx))),
                        )
                        .into_any_element(),
                );
                find.extend(op_error(&Op::Search, model, cx));
                if let Some(search) = &model.search {
                    find.extend(results(search, target, model, cx));
                }
            }
        }
        body.push(section("Search Modrinth", None, find, cx));
        body.extend(imported(model, cx));

        let mut actions = Vec::new();
        if let Some(name) = name {
            let profiles = model.profiles.iter().map(|p| (p.spec.name.clone(), p.spec.name.clone().into()));
            actions.push(dim("Add to", cx));
            actions.push(choice("target", "Add to profile", &name, profiles.collect(), |name, _, cx| {
                app::store(cx).update(cx, |s, cx| {
                    s.profile = Some(name);
                    cx.notify();
                });
            }));
        }
        page("Library", actions, body)
    }
}

use super::{
    library::{import_button, import_target},
    overview::go,
    widgets::{
        Field, busy, choice, dim, empty, error, facts, list_item, mono, number, op_button, op_error, row,
        rows, section, split_page, text, toggle, warning,
    },
};
use crate::{
    app, format,
    model::{AppModel, Op, OpState, Screen},
    profile_edit::{
        EUPHORIA_ID, EUPHORIA_PROJECT, Preset, ShaderControls, is_offered, move_pack, shader_key, unused_name,
    },
};
use frameport_core::{
    RENDERER_FLASHBACK, RENDERER_SIMULATED,
    api::{ImportKind, Request, ShaderOption},
    job::WorkerTarget,
    profile::{DiffReport, EncoderPolicy, ExportDefaults, ProfileRevision, ProfileSpec, VideoCodec},
};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, IntoElement, ParentElement, PathPromptOptions, Render,
    SharedString, Styled, Subscription, Window,
    assets::IconName,
    component::{
        Disableable, Selectable, Sizable, WindowExt,
        button::{Button, ButtonVariant, ButtonVariants},
        h_flex,
        menu::{DropdownMenu, PopupMenuItem},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
};

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Mods,
    Shader,
    Packs,
    Game,
    Export,
    Sync,
}

const PARTS: [(Part, &str); 6] = [
    (Part::Mods, "Runtime and mods"),
    (Part::Shader, "Shader"),
    (Part::Packs, "Resource packs"),
    (Part::Game, "Game"),
    (Part::Export, "Export"),
    (Part::Sync, "Differences"),
];

pub struct Profiles {
    part: Part,
    /// Name of the worker to compare with. The first one if unset.
    worker: Option<String>,
    /// Which options of a large shader pack are shown.
    options: Option<String>,
    _store: Subscription,
}

impl Profiles {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            part: Part::Mods,
            worker: None,
            options: None,
            _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()),
        }
    }
}

fn create(preset: Preset, cx: &mut App) {
    let store = app::store(cx);
    let names: Vec<_> = store.read(cx).model.profiles.iter().map(|p| p.spec.name.clone()).collect();
    let name = unused_name(preset.default_name(), names.iter().map(String::as_str));
    app::create_profile(cx, preset.spec(name));
}

fn new_menu(cx: &App) -> AnyElement {
    let enabled = app::store(cx).read(cx).model.is_online();
    Button::new("new-profile")
        .small()
        .outline()
        .icon(IconName::Plus)
        .label("New profile")
        .dropdown_caret(true)
        .disabled(!enabled)
        .dropdown_menu(|menu, _, _| {
            Preset::ALL.iter().fold(menu, |menu, preset| {
                menu.item(PopupMenuItem::new(preset.label()).on_click(move |_, _, cx| create(*preset, cx)))
            })
        })
        .into_any_element()
}

/// Calls `edit` on the named profile when a control changes.
fn editing<V: Clone + Send + Sync + 'static>(
    name: &str,
    edit: impl Fn(&mut ProfileSpec, V) + Clone + Send + Sync + 'static,
) -> impl Fn(V, &mut App) + Clone + 'static {
    let name = name.to_owned();
    move |value, cx| {
        let edit = edit.clone();
        app::edit_profile(cx, &name, move |spec| edit(spec, value.clone()));
    }
}

fn required(text: &str) -> Result<String, SharedString> {
    if text.is_empty() { Err("Enter a value.".into()) } else { Ok(text.to_owned()) }
}

fn mods(spec: &ProfileSpec, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let r = &spec.runtime;
    let name = &spec.name;
    let minecraft = editing(name, |s, v: String| s.runtime.minecraft = v);
    let loader = editing(name, |s, v: String| s.runtime.fabric_loader = v);
    let java = editing(name, |s, v| s.runtime.java_major = v);
    let memory = editing(name, |s, v| s.runtime.memory_mb = v);
    let renderer = editing(name, |s, v: String| s.renderer = v);
    let mut renderers: Vec<(String, SharedString)> = vec![
        (RENDERER_FLASHBACK.into(), "Flashback".into()),
        (RENDERER_SIMULATED.into(), "Simulated, for testing".into()),
    ];
    if !renderers.iter().any(|(id, _)| *id == spec.renderer) {
        renderers.push((spec.renderer.clone(), spec.renderer.clone().into()));
    }
    let runtime = rows(
        vec![
            row(
                "Renderer",
                "",
                choice("renderer", "Renderer", &spec.renderer, renderers, move |v, _, cx| renderer(v, cx)),
                cx,
            ),
            row(
                "Minecraft",
                "Must match the version the replays were recorded with",
                Field::new("minecraft", "Minecraft version", r.minecraft.clone(), move |t, cx| {
                    required(t).map(|v| minecraft(v, cx))
                })
                .width(120.),
                cx,
            ),
            row(
                "Fabric Loader",
                "",
                Field::new("loader", "Fabric Loader version", r.fabric_loader.clone(), move |t, cx| {
                    required(t).map(|v| loader(v, cx))
                })
                .width(120.),
                cx,
            ),
            row(
                "Java",
                "Major version",
                Field::new("java", "Java version", r.java_major.to_string(), move |t, cx| {
                    number(t, 8, 99).map(|v| java(v, cx))
                })
                .width(120.),
                cx,
            ),
            row(
                "Memory limit",
                "In MiB. More helps with large shaders and packs",
                Field::new("memory", "Memory limit in MiB", r.memory_mb.to_string(), move |t, cx| {
                    number(t, 1024, 131_072).map(|v| memory(v, cx))
                })
                .width(120.),
                cx,
            ),
        ],
        cx,
    );

    let entries: Vec<_> = spec
        .mods
        .iter()
        .map(|m| {
            let (id, label) = (m.id.clone(), m.id.clone());
            let enable = editing(name, move |s, on| {
                s.mods.iter_mut().filter(|m| m.id == id).for_each(|m| m.enabled = on);
            });
            let id = m.id.clone();
            let remove = editing(name, move |s, ()| s.mods.retain(|m| m.id != id));
            row(
                format!("{} {}", m.id, m.version),
                format!(
                    "{} · {} · {}",
                    format::source_kind(&m.asset.source),
                    format::bytes(m.asset.size),
                    format::short_digest(m.asset.digest.as_str())
                ),
                h_flex()
                    .gap_2()
                    .child(toggle(
                        SharedString::from(format!("mod-{label}")),
                        format!("Enable {label}"),
                        m.enabled,
                        enable,
                    ))
                    .child(remove_button(
                        format!("remove-mod-{label}"),
                        format!("Remove {label}"),
                        move |cx| remove((), cx),
                    )),
                cx,
            )
        })
        .collect();
    let import = Op::Import(Some(spec.name.clone()));
    let mut list = vec![if entries.is_empty() {
        dim("No mods yet. Flashback and Fabric API come from the worker's own installation.", cx)
    } else {
        rows(entries, cx)
    }];
    list.push(
        h_flex()
            .gap_2()
            .child(import_button(ImportKind::Mod, Some(spec.name.clone()), cx))
            .child(go("find-mods", "Search Modrinth", Screen::Library).ghost())
            .into_any_element(),
    );
    list.extend(op_error(&import, model, cx));
    vec![
        section("Runtime", None, vec![runtime], cx),
        section("Mods", Some("Each file is pinned by its digest."), list, cx),
    ]
}

fn remove_button(id: String, label: String, remove: impl Fn(&mut App) + 'static) -> Button {
    Button::new(SharedString::from(id))
        .ghost()
        .small()
        .icon(IconName::Trash)
        .tooltip("Remove")
        .accessibility_label(label)
        .on_click(move |_, _, cx| remove(cx))
}

/// More options than this are shown one group at a time.
const MANY_OPTIONS: usize = 60;
/// The group of options that the profile sets.
const CHANGED: &str = "Changed in this profile";

/// The mod that patches Complementary, or a way to add it.
fn euphoria(spec: &ProfileSpec, controls: Option<&ShaderControls>, cx: &App) -> Option<AnyElement> {
    let selection = spec.shader.as_ref()?;
    if let Some(m) = spec.mods.iter().find(|m| m.id == EUPHORIA_ID) {
        let enable = editing(&spec.name, |s, on| {
            s.mods.iter_mut().filter(|m| m.id == EUPHORIA_ID).for_each(|m| m.enabled = on);
        });
        let hint = match controls.and_then(|c| c.patched_by.as_ref()) {
            Some(_) => {
                "Patches this pack on the computer that renders. Its presets and options are listed here"
            }
            None => "Patches Complementary shader packs on the computer that renders",
        };
        let on = toggle("euphoria-on", "Use Euphoria Patches", m.enabled, enable);
        return Some(row(format!("Euphoria Patches {}", m.version), hint, on, cx));
    }
    if !format::pack_name(&selection.content).contains("Complementary") {
        return None;
    }
    let op = Op::AddMod { project: EUPHORIA_PROJECT.into(), profile: spec.name.clone() };
    let minecraft = spec.runtime.minecraft.clone();
    let add = op_button("add-euphoria", "Add from Modrinth", &op, cx).outline().on_click(move |_, _, cx| {
        let (project_id, minecraft) = (EUPHORIA_PROJECT.into(), minecraft.clone());
        app::call(cx, op.clone(), Request::CatalogResolve { project_id, version_id: None, minecraft });
    });
    let hint = "A mod with more effects, presets and options for Complementary";
    Some(row("Euphoria Patches", hint, add, cx))
}

/// Reads the options from a file that the game wrote.
fn settings_button(spec: &ProfileSpec, cx: &App) -> Button {
    let op = Op::ShaderSettings(spec.name.clone());
    let spec = spec.clone();
    op_button("shader-settings", "Import Iris settings…", &op, cx).outline().on_click(move |_, _, cx| {
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        let (op, spec) = (op.clone(), Box::new(spec.clone()));
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = choose.await else { return };
            let settings = paths.first().and_then(|p| p.to_str()).map(str::to_owned);
            if settings.is_some() {
                cx.update(|cx| app::call(cx, op, Request::ProfilesShader { spec, settings }));
            }
        })
        .detach();
    })
}

fn shader(
    spec: &ProfileSpec,
    shown: &Option<String>,
    this: gpui_kit::Entity<Profiles>,
    model: &AppModel,
    cx: &App,
) -> Vec<AnyElement> {
    let name = &spec.name;
    let import = |label: &'static str| {
        let button = import_button(ImportKind::Shader, Some(spec.name.clone()), cx).label(label);
        h_flex().child(button).into_any_element()
    };
    let failed = op_error(&Op::Import(Some(spec.name.clone())), model, cx);
    let Some(selection) = &spec.shader else {
        let mut body = vec![empty(
            IconName::SlidersHorizontal,
            "No shader pack",
            "Shots are rendered with the plain look of the game. Import a shader pack to change that. It needs Iris.",
            vec![import("Import shader pack…")],
            cx,
        )];
        body.extend(failed);
        return body;
    };

    let key = shader_key(spec).unwrap_or_default();
    let controls = model.shader_controls.get(&key);
    let reading = Op::Shader(key);
    let enable = editing(name, |s, on| s.shader.iter_mut().for_each(|x| x.enabled = on));
    let remove = editing(name, |s, ()| s.shader = None);
    let preset = editing(name, |s, v| {
        if let Some(shader) = &mut s.shader {
            shader.preset = v;
        }
    });
    let mut presets: Vec<(Option<String>, SharedString)> = vec![(None, "Default of the pack".into())];
    let known = controls.map(|c| c.presets.clone()).unwrap_or_default();
    presets.extend(known.iter().map(|p| (Some(p.clone()), p.clone().into())));
    if let Some(p) = selection.preset.clone().filter(|p| !known.contains(p)) {
        presets.push((Some(p.clone()), p.into()));
    }

    let mut lines = vec![
        row(
            format::pack_name(&selection.content).to_owned(),
            format::bytes(format::pack_size(&selection.content)),
            h_flex()
                .gap_2()
                .child(toggle("shader-on", "Use this shader pack", selection.enabled, enable))
                .child(remove_button("remove-shader".into(), "Remove shader pack".into(), move |cx| {
                    remove((), cx)
                })),
            cx,
        ),
        row(
            "Preset",
            "",
            choice("preset", "Shader preset", &selection.preset, presets, move |v, _, cx| preset(v, cx)),
            cx,
        ),
    ];
    if let Some(line) = euphoria(spec, controls, cx) {
        lines.insert(1, line);
    }
    let mut pack = vec![rows(lines, cx)];
    pack.push(
        h_flex()
            .gap_2()
            .child(import("Replace shader pack…"))
            .child(settings_button(spec, cx))
            .into_any_element(),
    );
    pack.extend(failed);
    let add = Op::AddMod { project: EUPHORIA_PROJECT.into(), profile: spec.name.clone() };
    let settings = Op::ShaderSettings(spec.name.clone());
    pack.extend([add, settings].iter().filter_map(|op| op_error(op, model, cx)));
    if let Some((_, unused)) =
        model.unused_settings.as_ref().filter(|(p, u)| *p == spec.name && !u.is_empty())
    {
        let detail = text(format!("This pack does not have them: {}.", unused.join(", ")));
        pack.push(warning("Some settings of the file were left out", detail, None, cx));
    }
    if let Some(controls) = controls {
        pack.extend(controls.warnings.iter().map(|w| warning("About this pack", text(w.clone()), None, cx)));
    }
    let mut body = vec![section("Shader pack", None, pack, cx)];

    match controls {
        None if model.is_busy(&reading) => body.push(dim("Reading the options of this pack…", cx)),
        None if let Some(OpState::Failed(e)) = model.op(&reading) => {
            let detail = text(e.message.clone());
            body.push(warning("The options of this pack are not available", detail, None, cx));
        }
        None => body.push(section(
            "Options",
            None,
            vec![dim(
                "The options of a pack are read when it is imported on this computer. Import it here to change them.",
                cx,
            )],
            cx,
        )),
        Some(controls) => {
            let mut groups: Vec<(&str, Vec<&ShaderOption>)> = Vec::new();
            for option in &controls.options {
                let screen = option.screen.as_deref().unwrap_or("Options");
                match groups.iter_mut().find(|(s, _)| *s == screen) {
                    Some((_, options)) => options.push(option),
                    None => groups.push((screen, vec![option])),
                }
            }
            let stale: Vec<_> =
                selection.options.iter().filter(|(k, v)| !is_offered(controls, k, v)).collect();
            if !stale.is_empty() {
                let lines = stale.into_iter().map(|(option, value)| {
                    let key = option.clone();
                    let remove = editing(name, move |s, ()| {
                        s.shader.iter_mut().for_each(|x| drop(x.options.remove(&key)));
                    });
                    let button = remove_button(
                        format!("remove-option-{option}"),
                        format!("Remove {option}"),
                        move |cx| remove((), cx),
                    );
                    row(option.clone(), format!("Set to {value}"), button, cx)
                });
                let hint = "Shots cannot start until these are removed or the pack fits again.";
                body.push(section("Not offered by this pack", Some(hint), vec![rows(lines.collect(), cx)], cx));
            }
            if controls.options.len() > MANY_OPTIONS {
                let set = |o: &&ShaderOption| selection.options.contains_key(&o.name);
                let changed: Vec<_> = controls.options.iter().filter(set).collect();
                if !changed.is_empty() {
                    groups.insert(0, (CHANGED, changed));
                }
                let known = shown.as_ref().and_then(|s| groups.iter().position(|(g, _)| g == s));
                let group = groups.swap_remove(known.unwrap_or(0));
                let mut names: Vec<_> = groups.iter().map(|(g, options)| (*g, options.len())).collect();
                names.push((group.0, group.1.len()));
                names.sort_by_key(|(g, _)| (*g != CHANGED, g.to_lowercase()));
                let names = names
                    .into_iter()
                    .map(|(g, n)| (g.to_owned(), SharedString::from(format!("{g} ({n})"))));
                let choose = choice(
                    "option-group",
                    "Options to show",
                    &group.0.to_owned(),
                    names.collect(),
                    move |group, _, cx| {
                        this.update(cx, |this, cx| {
                            this.options = Some(group);
                            cx.notify();
                        });
                    },
                );
                let about = format!("{} options in this pack", controls.options.len());
                body.push(rows(vec![row("Options", about, choose, cx)], cx));
                groups = vec![group];
            }
            for (screen, options) in groups {
                let options =
                    options.into_iter().map(|o| shader_option(name, o, selection.options.get(&o.name), cx));
                body.push(section(screen.to_owned(), None, vec![rows(options.collect(), cx)], cx));
            }
        }
    }
    body
}

fn shader_option(profile: &str, option: &ShaderOption, set: Option<&String>, cx: &App) -> AnyElement {
    let key = option.name.clone();
    let change = editing(profile, move |s, value: Option<String>| {
        let Some(shader) = &mut s.shader else { return };
        match value {
            Some(value) => drop(shader.options.insert(key.clone(), value)),
            None => drop(shader.options.remove(&key)),
        }
    });
    let mut values: Vec<(Option<String>, SharedString)> =
        vec![(None, format!("Preset or default ({})", readable(&option.default)).into())];
    values.extend(option.values.iter().map(|v| (Some(v.clone()), readable(v).into())));
    let label = option.label.clone().unwrap_or_else(|| option.name.clone());
    let hint = if option.label.is_some() { option.name.clone() } else { String::new() };
    row(
        label.clone(),
        hint,
        choice(
            SharedString::from(format!("option-{}", option.name)),
            label,
            &set.cloned(),
            values,
            move |v, _, cx| change(v, cx),
        ),
        cx,
    )
}

fn readable(value: &str) -> String {
    match value {
        "true" => "On".into(),
        "false" => "Off".into(),
        other => other.into(),
    }
}

fn packs(spec: &ProfileSpec, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let name = &spec.name;
    let last = spec.resource_packs.len().saturating_sub(1);
    let entries: Vec<_> = spec
        .resource_packs
        .iter()
        .enumerate()
        .map(|(i, pack)| {
            let label = format::pack_name(&pack.content).to_owned();
            // Someone else may have changed the list, so the place says nothing.
            let content = pack.content.clone();
            let enable = editing(name, move |s, on| {
                let same = s.resource_packs.iter_mut().filter(|p| p.content == content);
                same.for_each(|p| p.enabled = on);
            });
            let content = pack.content.clone();
            let order = editing(name, move |s, up| {
                if let Some(i) = s.resource_packs.iter().position(|p| p.content == content) {
                    move_pack(&mut s.resource_packs, i, up);
                }
            });
            let down = order.clone();
            let content = pack.content.clone();
            let remove = editing(name, move |s, ()| s.resource_packs.retain(|p| p.content != content));
            let mover = |id: &str, icon, tip: &'static str| {
                Button::new(SharedString::from(format!("{id}-{i}")))
                    .ghost()
                    .small()
                    .icon(icon)
                    .tooltip(tip)
                    .accessibility_label(format!("{tip}: {label}"))
            };
            row(
                format!("{}. {label}", i + 1),
                format::bytes(format::pack_size(&pack.content)),
                h_flex()
                    .gap_1()
                    .child(
                        mover("up", IconName::ArrowUp, "Raise priority")
                            .disabled(i == 0)
                            .on_click(move |_, _, cx| order(true, cx)),
                    )
                    .child(
                        mover("down", IconName::ArrowDown, "Lower priority")
                            .disabled(i == last)
                            .on_click(move |_, _, cx| down(false, cx)),
                    )
                    .child(toggle(
                        SharedString::from(format!("pack-{i}")),
                        format!("Enable {label}"),
                        pack.enabled,
                        enable,
                    ))
                    .child(remove_button(format!("remove-pack-{i}"), format!("Remove {label}"), move |cx| {
                        remove((), cx)
                    })),
                cx,
            )
        })
        .collect();
    let import = import_button(ImportKind::ResourcePack, Some(spec.name.clone()), cx);
    let failed = op_error(&Op::Import(Some(spec.name.clone())), model, cx);
    let mut body = if entries.is_empty() {
        vec![empty(
            IconName::Package,
            "No resource packs",
            "Shots use the game's own textures. Import a pack to replace them.",
            vec![import.into_any_element()],
            cx,
        )]
    } else {
        let hint = "The first pack wins where two change the same file.";
        vec![section(
            "Resource packs",
            Some(hint),
            vec![rows(entries, cx), h_flex().child(import).into_any_element()],
            cx,
        )]
    };
    body.extend(failed);
    body
}

const GAME_DEFAULT: &str = "Game default";

fn optional_number<T>(text: &str, min: T, max: T) -> Result<Option<T>, SharedString>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
{
    if text.is_empty() { Ok(None) } else { number(text, min, max).map(Some) }
}

fn game(spec: &ProfileSpec, cx: &App) -> Vec<AnyElement> {
    let g = &spec.game;
    let name = &spec.name;
    let field = |id: &'static str,
                 label: &'static str,
                 hint: &'static str,
                 value: Option<u32>,
                 min,
                 max,
                 set: fn(&mut ProfileSpec, Option<u32>)| {
        let change = editing(name, set);
        row(
            label,
            hint,
            Field::new(id, label, value.map(|v| v.to_string()).unwrap_or_default(), move |t, cx| {
                optional_number(t, min, max).map(|v| change(v, cx))
            })
            .placeholder(GAME_DEFAULT)
            .width(140.),
            cx,
        )
    };
    let pick = |id: &'static str,
                label: &'static str,
                value: &Option<String>,
                values: &[&str],
                set: fn(&mut ProfileSpec, Option<String>)| {
        let change = editing(name, set);
        let mut options: Vec<(Option<String>, SharedString)> = vec![(None, GAME_DEFAULT.into())];
        options.extend(values.iter().map(|v| (Some(v.to_string()), capital(v).into())));
        row(label, "", choice(id, label, value, options, move |v, _, cx| change(v, cx)), cx)
    };
    let entity = editing(name, |s, v| s.game.entity_distance = v);
    let pause = editing(name, |s, on: bool| s.game.pause_on_lost_focus = Some(on));
    let entity_text = g.entity_distance.map(|v| v.to_string()).unwrap_or_default();
    vec![section(
        "Game settings",
        Some("Leave a field empty to use the game's own default."),
        vec![rows(
            vec![
                field("render-distance", "Render distance", "Chunks", g.render_distance, 2, 64, |s, v| {
                    s.game.render_distance = v
                }),
                field(
                    "sim-distance",
                    "Simulation distance",
                    "Chunks",
                    g.simulation_distance,
                    2,
                    32,
                    |s, v| s.game.simulation_distance = v,
                ),
                row(
                    "Entity distance",
                    "Multiplier from 0.5 to 5",
                    Field::new("entity-distance", "Entity distance", entity_text, move |t, cx| {
                        optional_number(t, 0.5, 5.0).map(|v| entity(v, cx))
                    })
                    .placeholder(GAME_DEFAULT)
                    .width(140.),
                    cx,
                ),
                pick("graphics", "Graphics", &g.graphics, &["fast", "fancy", "fabulous"], |s, v| {
                    s.game.graphics = v
                }),
                pick("clouds", "Clouds", &g.clouds, &["off", "fast", "fancy"], |s, v| s.game.clouds = v),
                pick("particles", "Particles", &g.particles, &["all", "decreased", "minimal"], |s, v| {
                    s.game.particles = v
                }),
                field("biome-blend", "Biome blend", "Radius in blocks", g.biome_blend, 0, 7, |s, v| {
                    s.game.biome_blend = v
                }),
                field("gui-scale", "GUI scale", "0 is automatic", g.gui_scale, 0, 8, |s, v| {
                    s.game.gui_scale = v
                }),
                row(
                    "Pause when the game loses focus",
                    "Keep this off. A paused game cannot render in the background",
                    toggle(
                        "pause-focus",
                        "Pause when the game loses focus",
                        g.pause_on_lost_focus == Some(true),
                        pause,
                    ),
                    cx,
                ),
            ],
            cx,
        )],
        cx,
    )]
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn export(spec: &ProfileSpec, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let e = &spec.export;
    let name = &spec.name;
    let field = |id: &'static str,
                 label: &'static str,
                 hint: &'static str,
                 value: u32,
                 min,
                 max,
                 set: fn(&mut ExportDefaults, u32)| {
        let change = editing(name, move |s, v| set(&mut s.export, v));
        row(
            label,
            hint,
            Field::new(id, label, value.to_string(), move |t, cx| number(t, min, max).map(|v| change(v, cx)))
                .width(120.),
            cx,
        )
    };
    let fps = editing(name, |s, v| s.export.fps = v);
    // Shown in Mbit/s, kept in bit/s.
    let bitrate = editing(name, |s, v: f64| s.export.bitrate = (v * 1e6) as u32);
    let codec = editing(name, |s, v| s.export.codec = v);
    let encoder = editing(name, |s, v| s.export.encoder = v);
    let audio = editing(name, |s, on| s.export.audio = on);
    let supersampling = editing(name, |s, on| s.export.supersampling = on);

    let mut encoders: Vec<(EncoderPolicy, SharedString)> = vec![
        (EncoderPolicy::PreferSoftware, "Best quality, software".into()),
        (EncoderPolicy::PreferHardware, "Fastest, hardware".into()),
    ];
    let reported = model.workers.iter().filter_map(|w| w.info.as_ref()).flat_map(|i| &i.renderers);
    for name in reported.flat_map(|r| &r.encoders) {
        let exact = EncoderPolicy::Exact(name.clone());
        if !encoders.iter().any(|(e, _)| *e == exact) {
            encoders.push((exact, format!("Only {name}").into()));
        }
    }
    if let EncoderPolicy::Exact(name) = &e.encoder
        && !encoders.iter().any(|(known, _)| *known == e.encoder)
    {
        encoders.push((e.encoder.clone(), format!("Only {name}").into()));
    }

    let presets = Preset::ALL.map(|preset| {
        let apply = editing(name, move |s, ()| s.export = preset.export());
        Button::new(preset.default_name())
            .small()
            .outline()
            .label(preset.label())
            .selected(*e == preset.export())
            .on_click(move |_, _, cx| apply((), cx))
    });
    vec![
        section(
            "Presets",
            Some("Replaces every value below."),
            vec![h_flex().gap_2().flex_wrap().children(presets).into_any_element()],
            cx,
        ),
        section(
            "Export defaults",
            Some("A shot can set its own size, frame rate, bitrate and encoder."),
            vec![rows(
                vec![
                    field("width", "Width", "Pixels", e.width, 2, 16384, |e, v| e.width = v),
                    field("height", "Height", "Pixels", e.height, 2, 16384, |e, v| e.height = v),
                    row(
                        "Frame rate",
                        "Frames per second",
                        Field::new("fps", "Frame rate", e.fps.to_string(), move |t, cx| {
                            number(t, 1.0, 1000.0).map(|v| fps(v, cx))
                        })
                        .width(120.),
                        cx,
                    ),
                    row(
                        "Bitrate",
                        "Mbit/s",
                        Field::new(
                            "bitrate",
                            "Bitrate in Mbit/s",
                            (e.bitrate as f64 / 1e6).to_string(),
                            move |t, cx| number(t, 0.1, 1000.0).map(|v| bitrate(v, cx)),
                        )
                        .width(120.),
                        cx,
                    ),
                    row(
                        "Codec",
                        "",
                        choice(
                            "codec",
                            "Codec",
                            &e.codec,
                            vec![
                                (VideoCodec::H264, "H.264".into()),
                                (VideoCodec::H265, "H.265".into()),
                                (VideoCodec::Av1, "AV1".into()),
                                (VideoCodec::Prores, "ProRes".into()),
                            ],
                            move |v, _, cx| codec(v, cx),
                        ),
                        cx,
                    ),
                    row(
                        "Encoder",
                        "An exact encoder is never replaced. The shot fails if it is missing",
                        choice("encoder", "Encoder", &e.encoder, encoders, move |v, _, cx| encoder(v, cx)),
                        cx,
                    ),
                    row("Sound", "", toggle("audio", "Sound", e.audio, audio), cx),
                    row(
                        "Supersampling",
                        "Renders larger and scales down. Smoother edges, much slower",
                        toggle("supersampling", "Supersampling", e.supersampling, supersampling),
                        cx,
                    ),
                    field(
                        "warmup",
                        "Warm-up frames",
                        "Rendered and thrown away before the first shot, so that shaders and chunks are loaded",
                        e.warmup_frames,
                        0,
                        10_000,
                        |e, v| e.warmup_frames = v,
                    ),
                ],
                cx,
            )],
            cx,
        ),
    ]
}

fn differences(
    spec: &ProfileSpec,
    chosen: &Option<String>,
    this: gpui_kit::Entity<Profiles>,
    model: &AppModel,
    cx: &App,
) -> Vec<AnyElement> {
    let Some(worker) = chosen
        .as_ref()
        .filter(|w| model.workers.iter().any(|e| e.name == **w))
        .or(model.workers.first().map(|w| &w.name))
        .cloned()
    else {
        return vec![empty(
            IconName::MonitorSmartphone,
            "No computer to compare with",
            "Add a computer that renders under Devices, or let this one render under Settings.",
            vec![go("to-devices", "Open devices", Screen::Devices).into_any_element()],
            cx,
        )];
    };
    let names = model.workers.iter().map(|w| {
        let shown = if w.target == WorkerTarget::Local { "This computer".into() } else { w.name.clone() };
        (w.name.clone(), SharedString::from(shown))
    });
    let request = |sync: bool| {
        let (profile, worker) = (spec.name.clone(), worker.clone());
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            let (profile, worker) = (profile.clone(), worker.clone());
            if sync {
                app::call(cx, Op::Sync, Request::ProfilesSync { profile, worker });
            } else {
                app::call(cx, Op::Diff, Request::ProfilesDiff { profile, worker });
            }
        }
    };
    let mut body = vec![
        h_flex()
            .gap_2()
            .child(choice("compare-with", "Compare with", &worker, names.collect(), move |worker, _, cx| {
                this.update(cx, |this, cx| {
                    this.worker = Some(worker);
                    cx.notify();
                });
            }))
            .child(op_button("compare", "Compare", &Op::Diff, cx).outline().on_click(request(false)))
            .child(op_button("sync", "Sync now", &Op::Sync, cx).primary().on_click(request(true)))
            .into_any_element(),
    ];
    body.extend([Op::Diff, Op::Sync].iter().filter_map(|op| op_error(op, model, cx)));
    match model.diffs.get(&(spec.name.clone(), worker)) {
        Some(report) => body.extend(difference(report, cx)),
        None => body.push(dim(
            "Compare shows what the computer is missing. Shots sync by themselves; syncing now only saves time later.",
            cx,
        )),
    }
    body
}

fn difference(report: &DiffReport, cx: &App) -> Vec<AnyElement> {
    let mut body = Vec::new();
    let summary = if report.ready {
        "Everything is in place. Shots can start at once."
    } else if !report.problems.is_empty() || !report.approvals.is_empty() {
        "Shots with this profile cannot start yet."
    } else {
        "Some files are sent before the first shot."
    };
    body.push(section(
        "Result",
        None,
        vec![
            text(summary),
            facts(
                vec![
                    ("To send", text(format::bytes(report.transfer_bytes))),
                    (
                        "Disk space",
                        text(format!(
                            "{} needed, {} free",
                            format::bytes(report.required_bytes),
                            format::bytes(report.free_bytes)
                        )),
                    ),
                    ("Effect", text(format::restart(report.restart))),
                ],
                cx,
            ),
        ],
        cx,
    ));
    body.extend(report.problems.iter().map(|p| error(p, None, cx)));
    body.extend(
        report.substitutions.iter().map(|s| warning("A setting will be replaced", text(s.clone()), None, cx)),
    );
    if !report.approvals.is_empty() {
        let items = report.approvals.iter().map(|a| {
            let about = format!(
                "Version {} · {} · {}",
                a.version,
                format::source(&a.source),
                format::short_digest(a.digest.as_str())
            );
            row(a.label.clone(), about, dim("Waits for approval", cx), cx)
        });
        let hint = "Approve these on the computer that renders, under Devices.";
        body.push(section("Needs approval", Some(hint), vec![rows(items.collect(), cx)], cx));
    }
    if !report.missing.is_empty() {
        let items = report
            .missing
            .iter()
            .map(|m| row(m.label.clone(), format::source(&m.source), dim(format::bytes(m.size), cx), cx));
        body.push(section("Missing files", None, vec![rows(items.collect(), cx)], cx));
    }
    body
}

fn title(profile: &ProfileRevision, model: &AppModel, cx: &App) -> AnyElement {
    let spec = profile.spec.clone();
    let names: Vec<_> = model.profiles.iter().map(|p| p.spec.name.clone()).collect();
    let copy = Button::new("duplicate").small().ghost().icon(IconName::Copy).label("Duplicate").on_click(
        move |_, _, cx| {
            let name = unused_name(&spec.name, names.iter().map(String::as_str));
            app::create_profile(cx, ProfileSpec { name, ..spec.clone() });
        },
    );
    let (id, name) = (profile.profile_id.clone(), profile.spec.name.clone());
    let op = Op::DeleteProfile(id.clone());
    let delete = op_button("delete-profile", "Delete…", &op, cx).ghost().on_click(move |_, window, cx| {
        let (id, name) = (id.clone(), name.clone());
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let id = id.clone();
            dialog
                .confirm()
                .title(format!("Delete {name}?"))
                .description("Shots that were already sent keep the revision they were sent with.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let request = Request::ProfilesDelete { profile_id: id.clone() };
                    app::call(cx, Op::DeleteProfile(id.clone()), request);
                    true
                })
        });
    });
    let saving = busy(cx, &Op::SaveProfile).then(|| dim("Saving…", cx));
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div().text_lg().font_weight(FontWeight::MEDIUM).child(profile.spec.name.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .child(dim(
                                    format!(
                                        "Revision {} · {}",
                                        profile.number,
                                        format::ago(&profile.created_at, format::now_ms())
                                    ),
                                    cx,
                                ))
                                .child(mono(format::short_digest(profile.digest.as_str()), cx))
                                .children(saving),
                        ),
                )
                .child(copy)
                .child(delete),
        )
        .children(op_error(&op, model, cx))
        .children(op_error(&Op::SaveProfile, model, cx))
        .into_any_element()
}

impl Render for Profiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = app::store(cx);
        let s = store.read(cx);
        let model = &s.model;
        let actions = vec![new_menu(cx)];
        let Some(profile) = import_target(s) else {
            let detail = if model.is_online() {
                "A profile holds everything a render depends on: the Minecraft version, mods, shaders, resource \
                 packs, game settings and export settings. Each change makes a new revision."
            } else {
                "Profiles are kept by the Frameport service, which is not connected."
            };
            let mut body = vec![empty(IconName::SlidersHorizontal, "No profiles yet", detail, vec![], cx)];
            body.extend(op_error(&Op::SaveProfile, model, cx));
            return super::widgets::page("Profiles", actions, body);
        };

        let list = v_flex()
            .w_full()
            .gap_px()
            .children(model.profiles.iter().map(|p| {
                let name = p.spec.name.clone();
                list_item(
                    SharedString::from(format!("profile-{name}")),
                    name.clone(),
                    p.profile_id == profile.profile_id,
                    v_flex()
                        .child(div().truncate().child(name.clone()))
                        .child(dim(
                            format!(
                                "{} × {}, {} fps",
                                p.spec.export.width, p.spec.export.height, p.spec.export.fps
                            ),
                            cx,
                        ))
                        .into_any_element(),
                    move |_, cx| {
                        app::store(cx).update(cx, |s, cx| {
                            s.profile = Some(name.clone());
                            cx.notify();
                        });
                    },
                    cx,
                )
            }))
            .into_any_element();

        let selected = PARTS.iter().position(|(p, _)| *p == self.part).unwrap_or_default();
        let choose = this.clone();
        let tabs = TabBar::new("profile-parts")
            .underline()
            .small()
            .selected_index(selected)
            .children(PARTS.map(|(_, label)| Tab::new().label(label)))
            .on_click(move |i, _, cx| {
                let part = PARTS[*i].0;
                choose.update(cx, |this, cx| {
                    this.part = part;
                    cx.notify();
                });
            });
        let spec = &profile.spec;
        let part = match self.part {
            Part::Mods => mods(spec, model, cx),
            Part::Shader => shader(spec, &self.options, this, model, cx),
            Part::Packs => packs(spec, model, cx),
            Part::Game => game(spec, cx),
            Part::Export => export(spec, model, cx),
            Part::Sync => differences(spec, &self.worker, this, model, cx),
        };
        // Fields keep their state by ID, so each profile needs its own.
        let detail = v_flex()
            .gap_6()
            .child(title(profile, model, cx))
            .child(tabs)
            .child(
                gpui_kit::InteractiveElement::id(
                    v_flex(),
                    SharedString::from(profile.profile_id.to_string()),
                )
                .gap_6()
                .children(part),
            )
            .into_any_element();
        split_page("Profiles", actions, list, detail, cx)
    }
}

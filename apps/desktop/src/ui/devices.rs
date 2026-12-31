use super::widgets::{
    choice, dim, empty, error, facts, mono, op_button, op_error, page, row, rows, section, text,
};
use crate::{
    app, format,
    model::{AppModel, Op},
};
use frameport_core::{
    PeerId, Timestamp,
    api::Request,
    peer::{Approval, Grant, PeerRecord, Permission},
};
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, WindowExt,
        button::{Button, ButtonVariant, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    div, px,
};
use std::time::Duration;

/// Both ways to pair. Also shown during the first run.
pub struct Pairing {
    fields: Option<Fields>,
    /// Ends the display of a code when it expires.
    expiry: Option<(Timestamp, Task<()>)>,
    _store: Subscription,
}

struct Fields {
    address: Entity<InputState>,
    code: Entity<InputState>,
    _enter: Subscription,
}

impl Pairing {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { fields: None, expiry: None, _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()) }
    }

    fn fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &Fields {
        self.fields.get_or_insert_with(|| {
            let mut input = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            let (address, code) = (input("Address or internet invitation"), input("Code"));
            let enter = cx.subscribe(&code, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.connect(cx);
                }
            });
            Fields { address, code, _enter: enter }
        })
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(fields) = &self.fields else { return };
        let read = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let (mut address, mut code) = (read(&fields.address), read(&fields.code));
        if address.starts_with("fp1-")
            && let Some((id, pin)) = address.split_once(':')
        {
            code = pin.to_owned();
            address = id.to_owned();
        }
        if !address.is_empty() && !code.is_empty() {
            app::call(cx, Op::PairEnter, Request::DevicesPairConnect { address, code });
        }
    }

    /// The code stops working by itself. Say so without being asked.
    fn watch_expiry(&mut self, cx: &mut Context<Self>) {
        let expires = app::store(cx).read(cx).model.pairing.as_ref().map(|p| p.expires_at.clone());
        if self.expiry.as_ref().map(|(at, _)| at) == expires.as_ref() {
            return;
        }
        self.expiry = expires.map(|at| {
            let left = at.unix_millis().unwrap_or_default() - format::now_ms();
            let timer = cx.background_executor().timer(Duration::from_millis(left.max(0) as u64 + 50));
            let task = cx.spawn(async move |this, cx| {
                timer.await;
                // Gone with the screen.
                let _ = this.update(cx, |_, cx| cx.notify());
            });
            (at, task)
        });
    }
}

fn shown_code(model: &AppModel, cx: &App) -> AnyElement {
    let show = |label| {
        op_button("show-code", label, &Op::PairShow, cx)
            .primary()
            .on_click(|_, _, cx| app::call(cx, Op::PairShow, Request::DevicesPairListen))
    };
    let Some(session) = &model.pairing else {
        let mut actions = h_flex().gap_3().child(show("Show a code"));
        if model.settings.as_ref().is_some_and(|s| s.internet && s.roles.worker) {
            actions = actions.child(
                op_button("internet-code", "Internet invitation", &Op::PairShow, cx)
                    .outline()
                    .on_click(|_, _, cx| app::call(cx, Op::PairShow, Request::DevicesInternetListen)),
            );
        }
        return actions.into_any_element();
    };
    let left = session.expires_at.unix_millis().unwrap_or_default() - format::now_ms();
    if left <= 0 {
        return h_flex()
            .gap_3()
            .child(dim("The code has expired.", cx))
            .child(show("Show a new code"))
            .into_any_element();
    }
    let minutes = format::count((left as usize).div_ceil(60_000), "minute", "minutes");
    if let Some(id) = session.addresses.first().filter(|a| a.starts_with("fp1-")) {
        let invitation = format!("{id}:{}", session.code);
        return v_flex()
            .gap_2()
            .child(dim(format!("Private invitation. Works once for less than {minutes}."), cx))
            .child(mono(invitation.clone(), cx))
            .child(
                h_flex().gap_2().child(copy_button("copy-invitation", "Copy invitation", invitation)).child(
                    op_button("hide-code", "Cancel", &Op::PairCancel, cx)
                        .ghost()
                        .on_click(|_, _, cx| app::call(cx, Op::PairCancel, Request::DevicesPairCancel)),
                ),
            )
            .into_any_element();
    }
    v_flex()
        .gap_3()
        .child(
            h_flex()
                .gap_4()
                .child(
                    div()
                        .id("pairing-code")
                        .aria_label(format!("Pairing code {}", session.code))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(28.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(session.code.clone()),
                )
                .child(
                    op_button("hide-code", "Cancel", &Op::PairCancel, cx)
                        .ghost()
                        .on_click(|_, _, cx| app::call(cx, Op::PairCancel, Request::DevicesPairCancel)),
                ),
        )
        .child(dim(
            format!("Works once, for less than {minutes}. Enter it on the other computer with this address:"),
            cx,
        ))
        .child(mono(session.addresses.join("  "), cx))
        .into_any_element()
}

fn copy_button(id: &'static str, label: &'static str, value: String) -> Button {
    Button::new(id)
        .small()
        .outline()
        .icon(IconName::Copy)
        .label(label)
        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value.clone())))
}

fn found(this: &Entity<Pairing>, model: &AppModel, cx: &App) -> Vec<AnyElement> {
    let search = op_button("discover", "Search the network", &Op::Discover, cx)
        .outline()
        .icon(IconName::Radar)
        .on_click(|_, _, cx| app::call(cx, Op::Discover, Request::DevicesDiscover));
    let mut body = vec![h_flex().child(search).into_any_element()];
    body.extend(op_error(&Op::Discover, model, cx));
    let Some(discovery) = &model.discovery else { return body };
    body.extend(discovery.problems.iter().map(|p| error(p, None, cx)));
    if discovery.peers.is_empty() {
        body.push(dim(
            "No other computer answered. Check that Frameport is open there, or enter its address by hand.",
            cx,
        ));
        return body;
    }
    let items = discovery.peers.iter().map(|peer| {
        let address = peer.addresses.first().cloned().unwrap_or_default();
        let this = this.clone();
        let label = format!("Use {address}");
        let choose = Button::new(SharedString::from(format!("use-{}", peer.instance)))
            .small()
            .outline()
            .label("Use this address")
            .accessibility_label(label)
            .on_click(move |_, window, cx| {
                let address = address.clone();
                this.update(cx, |this, cx| {
                    let fields = this.fields(window, cx);
                    let (field, code) = (fields.address.clone(), fields.code.clone());
                    field.update(cx, |f, cx| f.set_value(address, window, cx));
                    code.update(cx, |c, cx| c.focus(window, cx));
                });
            });
        row(
            peer.addresses.join(", "),
            "Unverified. The code proves that it is the right computer",
            choose,
            cx,
        )
    });
    body.push(rows(items.collect(), cx));
    body
}

impl Render for Pairing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_expiry(cx);
        let fields = self.fields(window, cx);
        let (address, code) = (fields.address.clone(), fields.code.clone());
        let this = cx.entity();
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let connect = this.clone();
        let paired = model.paired.as_ref().and_then(|id| model.devices.iter().find(|d| d.id == *id));
        let mut show = vec![shown_code(model, cx)];
        if model.settings.as_ref().is_some_and(|s| s.internet) {
            if let Some(id) = &model.public_id {
                show.push(mono(id.clone(), cx));
                show.push(copy_button("copy-enrollment", "Copy device ID", id.clone()).into_any_element());
            } else {
                show.push(
                    op_button("show-id", "Show device ID", &Op::Identity, cx)
                        .outline()
                        .on_click(|_, _, cx| app::call(cx, Op::Identity, Request::DevicesIdentity))
                        .into_any_element(),
                );
            }
            show.extend(op_error(&Op::Identity, model, cx));
        }
        show.extend([Op::PairShow, Op::PairCancel].iter().filter_map(|op| op_error(op, model, cx)));
        let mut enter = found(&this, model, cx);
        enter.push(
            h_flex()
                .gap_2()
                .child(div().flex_1().child(Input::new(&address).id("address").small().aria_label("Address")))
                .child(
                    div().w(px(140.)).child(Input::new(&code).id("code").small().aria_label("Pairing code")),
                )
                .child(
                    op_button("pair", "Pair", &Op::PairEnter, cx)
                        .primary()
                        .on_click(move |_, _, cx| connect.update(cx, |this, cx| this.connect(cx))),
                )
                .into_any_element(),
        );
        enter.extend(op_error(&Op::PairEnter, model, cx));
        v_flex()
            .w_full()
            .gap_6()
            .children(paired.map(|d| {
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::CircleCheck).size_4().text_color(cx.theme().success))
                    .child(format!("{} joined your network.", d.name))
            }))
            .child(section(
                "Show a code here",
                Some("Then enter it on the computer that joins, or that this one joins."),
                show,
                cx,
            ))
            .child(section("Enter a code from the other computer", None, enter, cx))
    }
}

pub struct Devices {
    pairing: Entity<Pairing>,
    open: Option<PeerId>,
    adding: bool,
    _store: Subscription,
}

impl Devices {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            pairing: cx.new(Pairing::new),
            open: None,
            adding: false,
            _store: cx.observe(&app::store(cx), |_, _, cx| cx.notify()),
        }
    }
}

fn approval(a: &Approval, model: &AppModel, cx: &App) -> AnyElement {
    let from = a.peer_id.as_ref().map_or("This computer".to_owned(), |id| {
        model.devices.iter().find(|d| d.id == *id).map_or("An unknown device".into(), |d| d.name.clone())
    });
    let op = Op::Decide(a.id.clone());
    let decide = |id: &str, label, grant| {
        let (approval_id, op) = (a.id.clone(), op.clone());
        op_button(SharedString::from(format!("{id}-{}", a.id)), label, &op, cx)
            .accessibility_label(format!("{label} {}", a.label))
            .on_click(move |_, _, cx| {
                let request = Request::ApprovalsDecide { approval_id: approval_id.clone(), grant };
                app::call(cx, op.clone(), request)
            })
    };
    v_flex()
        .py_3()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(a.label.clone()))
                .child(decide("deny", "Deny", false).outline())
                .child(decide("approve", "Approve", true).primary()),
        )
        .child(facts(
            vec![
                ("Requested by", text(format!("{from}, {}", format::ago(&a.requested_at, format::now_ms())))),
                ("Permission", text(format::permission(a.permission).0.to_owned())),
                ("Version", text(a.version.clone())),
                ("Stated source", text(format::source(&a.source))),
                ("Digest", mono(a.digest.to_string(), cx)),
            ],
            cx,
        ))
        .children(op_error(&op, model, cx))
        .into_any_element()
}

const PERMISSIONS: [Permission; 5] = [
    Permission::SubmitRenders,
    Permission::SyncResourcePacks,
    Permission::SyncShaders,
    Permission::ChangeSettings,
    Permission::InstallMods,
];

fn permissions(device: &PeerRecord, cx: &App) -> AnyElement {
    let items = PERMISSIONS.map(|permission| {
        let (label, hint) = format::permission(permission);
        let mut grants: Vec<(Grant, SharedString)> = vec![(Grant::Allow, "Allow".into())];
        if permission == Permission::InstallMods {
            grants.push((Grant::Ask, "Ask each time".into()));
        }
        grants.push((Grant::Deny, "Deny".into()));
        let (peer_id, now) = (device.id.clone(), device.permissions.clone());
        let id = SharedString::from(format!("{permission:?}-{peer_id}"));
        let control = choice(id, label, &device.permissions.get(permission), grants, move |grant, _, cx| {
            let mut permissions = now.clone();
            permissions.0.insert(permission, grant);
            let request = Request::DevicesSetPermissions { peer_id: peer_id.clone(), permissions };
            app::call(cx, Op::Permissions(peer_id.clone()), request);
        });
        row(label, hint, control, cx)
    });
    section("What this device may do here", None, vec![rows(items.into(), cx)], cx)
}

/// Who brought the device into the network, as seen from here.
fn added_by(d: &PeerRecord, model: &AppModel) -> String {
    match &d.introduced_by {
        None => "Paired with this computer".into(),
        Some(id) => model.devices.iter().find(|p| p.id == *id).map_or_else(
            || "Another computer of the network".into(),
            |p| format!("{}, which told this computer", p.name),
        ),
    }
}

fn device(d: &PeerRecord, open: bool, this: &Entity<Devices>, model: &AppModel, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (icon, colour) = if d.connected {
        (IconName::CircleCheck, theme.success)
    } else {
        (IconName::Unplug, theme.muted_foreground)
    };
    let seen = match (&d.last_seen, d.connected) {
        (_, true) => "connected".to_owned(),
        (Some(at), _) => format!("last seen {}", format::ago(at, format::now_ms())),
        (None, _) => "not seen yet".into(),
    };
    let (id, name, this) = (d.id.clone(), d.name.clone(), this.clone());
    let toggle = Button::new(SharedString::from(format!("open-{id}")))
        .small()
        .ghost()
        .label(if open { "Close" } else { "Manage" })
        .aria_expanded(open)
        .accessibility_label(format!("Manage {name}"))
        .on_click(move |_, _, cx| {
            this.update(cx, |this, cx| {
                this.open = (!open).then(|| id.clone());
                cx.notify();
            })
        });
    let head = h_flex()
        .gap_3()
        .py_2()
        .child(Icon::new(icon).size_4().text_color(colour))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(d.name.clone())
                .child(dim(format!("{} · {seen}", format::roles(d.roles)), cx)),
        )
        .child(toggle);
    if !open {
        return head.into_any_element();
    }
    let (peer_id, op) = (d.id.clone(), Op::Revoke(d.id.clone()));
    let revoke =
        op_button("revoke", "Remove from network…", &op, cx).danger().outline().on_click(move |_, window, cx| {
            let (peer_id, name) = (peer_id.clone(), name.clone());
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let peer_id = peer_id.clone();
                dialog
                    .confirm()
                    .title(format!("Remove {name}?"))
                    .description(
                        "Every computer of your network disconnects it. It can do nothing there until you pair \
                         it again.",
                    )
                    .ok_text("Remove")
                    .ok_variant(ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        let request = Request::DevicesRevoke { peer_id: peer_id.clone() };
                        app::call(cx, Op::Revoke(peer_id.clone()), request);
                        true
                    })
            });
        });
    v_flex()
        .pb_4()
        .gap_4()
        .child(head)
        .child(permissions(d, cx))
        .child(facts(
            vec![
                ("Joined", text(format::ago(&d.paired_at, format::now_ms()))),
                ("Added by", text(added_by(d, model))),
                ("Addresses", mono(d.addresses.join("  "), cx)),
            ],
            cx,
        ))
        .children(op_error(&Op::Permissions(d.id.clone()), model, cx))
        .children(op_error(&op, model, cx))
        .child(h_flex().child(revoke))
        .into_any_element()
}

impl Render for Devices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = app::store(cx);
        let model = &store.read(cx).model;
        let devices: Vec<_> = model.devices.iter().filter(|d| !d.revoked).collect();
        let mut body = Vec::new();
        if !model.approvals.is_empty() {
            let items = model.approvals.iter().map(|a| approval(a, model, cx)).collect();
            let hint = "Mods run with the same rights as any program. Approve only what you know.";
            body.push(section("Waiting for your approval", Some(hint), vec![rows(items, cx)], cx));
        }
        if devices.is_empty() {
            body.push(empty(
                IconName::MonitorSmartphone,
                "No other computers",
                "Add the computers that render, or the one you edit on. A computer that joins one of your \
                 computers joins all of them. Frameport must be open on both.",
                vec![],
                cx,
            ));
            body.push(self.pairing.clone().into_any_element());
        } else {
            if self.adding {
                body.push(self.pairing.clone().into_any_element());
            }
            let items = devices
                .iter()
                .map(|d| device(d, self.open.as_ref() == Some(&d.id), &this, model, cx))
                .collect();
            let hint = "A computer that joins any of these joins all of them.";
            body.push(section("Your network", Some(hint), vec![rows(items, cx)], cx));
        }
        let label = if self.adding { "Done" } else { "Add a computer" };
        let action = (!devices.is_empty()).then(|| {
            Button::new("add-device")
                .small()
                .outline()
                .label(label)
                .disabled(!model.is_online())
                .on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        this.adding = !this.adding;
                        cx.notify();
                    })
                })
                .into_any_element()
        });
        page("Devices", action.into_iter().collect(), body)
    }
}

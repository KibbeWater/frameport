//! Building blocks shared by the screens. Spacing uses steps of 4, 8, 12, 16
//! and 24 pixels.

use crate::{
    app, format,
    model::{AppModel, Op, OpState},
};
use frameport_core::{
    Error,
    job::{Job, JobState},
};
use gpui_kit::{
    AnyElement, App, AppContext, Context, ElementId, Entity, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        progress::Progress,
        scroll::ScrollableElement,
        switch::Switch,
        v_flex,
    },
    div,
    prelude::FluentBuilder,
    px, relative,
};
use std::rc::Rc;

pub fn busy(cx: &App, op: &Op) -> bool {
    app::store(cx).read(cx).model.is_busy(op)
}

/// A screen: title, actions on the right and a scrolling body.
pub fn page(title: &'static str, actions: Vec<AnyElement>, body: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .size_full()
        .child(header(title, actions))
        .child(
            v_flex()
                .id(title)
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().w_full().max_w(px(880.)).px_6().pb_6().gap_6().children(body)),
        )
        .into_any_element()
}

/// A screen with a list on the left and the selected item on the right.
pub fn split_page(
    title: &'static str,
    actions: Vec<AnyElement>,
    list: AnyElement,
    detail: AnyElement,
    cx: &App,
) -> AnyElement {
    let line = cx.theme().border;
    v_flex()
        .size_full()
        .child(header(title, actions))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .border_t_1()
                .border_color(line)
                .child(
                    v_flex()
                        .id("list-pane")
                        .w(px(212.))
                        .flex_shrink_0()
                        .h_full()
                        .border_r_1()
                        .border_color(line)
                        .overflow_y_scrollbar()
                        .child(v_flex().w_full().p_2().child(list)),
                )
                .child(
                    v_flex()
                        .id("detail-pane")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scrollbar()
                        .child(v_flex().w_full().max_w(px(760.)).p_6().gap_6().child(detail)),
                ),
        )
        .into_any_element()
}

fn header(title: &'static str, actions: Vec<AnyElement>) -> impl IntoElement {
    h_flex()
        .px_6()
        .py_4()
        .gap_2()
        .flex_shrink_0()
        .child(
            div()
                .id("screen-title")
                .role(Role::Heading)
                .aria_label(title)
                .aria_level(1)
                .flex_1()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(actions)
}

/// A titled group. Children are separated by space, rows by hairlines.
pub fn section(
    title: impl Into<SharedString>,
    hint: Option<&str>,
    children: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    let title = title.into();
    v_flex()
        .w_full()
        .gap_3()
        .child(
            v_flex()
                .child(
                    div()
                        .id(title.clone())
                        .role(Role::Heading)
                        .aria_label(title.clone())
                        .aria_level(2)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(hint.map(|h| dim(h.to_owned(), cx))),
        )
        .children(children)
        .into_any_element()
}

/// Rows between hairlines.
pub fn rows(children: Vec<AnyElement>, cx: &App) -> AnyElement {
    let line = cx.theme().border;
    v_flex()
        .w_full()
        .border_t_1()
        .border_color(line)
        .children(children.into_iter().map(|row| div().w_full().border_b_1().border_color(line).child(row)))
        .into_any_element()
}

/// Label and explanation on the left, control on the right.
pub fn row(
    label: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let hint = hint.into();
    h_flex()
        .w_full()
        .min_h(px(44.))
        .py_2()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(label.into())
                .when(!hint.is_empty(), |this| this.child(dim(hint, cx))),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

pub fn dim(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into()).into_any_element()
}

pub fn mono(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(cx.theme().mono_font_size)
        .child(text.into())
        .into_any_element()
}

/// Two columns of names and values.
pub fn facts(items: Vec<(&'static str, AnyElement)>, cx: &App) -> AnyElement {
    v_flex()
        .w_full()
        .gap_1()
        .children(items.into_iter().map(|(name, value)| {
            h_flex()
                .items_start()
                // The same for every size of text, so that the first lines align.
                .line_height(px(20.))
                .gap_4()
                .child(div().w(px(144.)).flex_shrink_0().child(dim(name, cx)))
                .child(div().flex_1().min_w_0().child(value))
        }))
        .into_any_element()
}

pub fn text(value: impl Into<SharedString>) -> AnyElement {
    div().child(value.into()).into_any_element()
}

/// What this place is for and how to fill it.
pub fn empty(
    icon: IconName,
    title: &'static str,
    detail: impl Into<SharedString>,
    actions: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .w_full()
        .max_w(px(460.))
        .py_6()
        .gap_3()
        .child(Icon::new(icon).size_6().text_color(cx.theme().muted_foreground))
        .child(
            v_flex()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(cx.theme().muted_foreground).child(detail.into())),
        )
        .when(!actions.is_empty(), |this| this.child(h_flex().gap_2().children(actions)))
        .into_any_element()
}

pub fn error(error: &Error, action: Option<AnyElement>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let code = format::error_code(error.code);
    let next = format::next_step(error);
    notice(
        IconName::CircleX,
        theme.danger,
        SharedString::from(error.message.clone()),
        v_flex()
            .gap_1()
            .child(next)
            .children(error.required.as_ref().map(|needed| {
                let found = error.available.as_deref().unwrap_or("nothing");
                format!("Needed: {needed}. Found: {found}.")
            }))
            .child(mono(code, cx))
            .into_any_element(),
        action,
        cx,
    )
}

pub fn warning(
    title: impl Into<SharedString>,
    detail: AnyElement,
    action: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    notice(IconName::TriangleAlert, cx.theme().warning, title.into(), detail, action, cx)
}

fn notice(
    icon: IconName,
    colour: gpui_kit::Hsla,
    title: SharedString,
    detail: AnyElement,
    action: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    h_flex()
        .id(ElementId::from(SharedString::from(format!("notice-{title}"))))
        .role(Role::Alert)
        .aria_label(title.clone())
        .w_full()
        .items_start()
        .gap_3()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(colour.opacity(0.45))
        .bg(colour.opacity(0.06))
        .child(Icon::new(icon).size_4().mt(px(3.)).flex_shrink_0().text_color(colour))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_sm().text_color(cx.theme().muted_foreground).child(detail)),
        )
        .children(action)
        .into_any_element()
}

/// The failure of the last try, next to the control that caused it.
pub fn op_error(op: &Op, model: &AppModel, cx: &App) -> Option<AnyElement> {
    let Some(OpState::Failed(failure)) = model.op(op) else { return None };
    let (op, id) = (op.clone(), SharedString::from(format!("dismiss-{op:?}")));
    let dismiss = Button::new(id).ghost().xsmall().icon(IconName::X).accessibility_label("Dismiss").on_click(
        move |_, _, cx| {
            app::store(cx).update(cx, |s, cx| {
                s.model.clear(&op);
                cx.notify();
            });
        },
    );
    Some(error(failure, Some(dismiss.into_any_element()), cx))
}

/// A button for one operation: it spins while that runs.
pub fn op_button(id: impl Into<ElementId>, label: &'static str, op: &Op, cx: &App) -> Button {
    let store = app::store(cx);
    let model = &store.read(cx).model;
    let busy = model.is_busy(op);
    Button::new(id).small().label(label).loading(busy).disabled(busy || !model.is_online())
}

pub fn state_icon(state: JobState, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (icon, colour) = match state {
        JobState::Completed => (IconName::CircleCheck, theme.success),
        JobState::Failed => (IconName::CircleX, theme.danger),
        JobState::Cancelled | JobState::Cancelling => (IconName::CircleSlash, theme.muted_foreground),
        JobState::Paused => (IconName::CirclePause, theme.warning),
        JobState::WaitingForWorker => (IconName::Unplug, theme.warning),
        JobState::Queued => (IconName::Clock, theme.muted_foreground),
        _ => (IconName::CircleDashed, theme.primary),
    };
    Icon::new(icon).size_4().flex_shrink_0().text_color(colour).into_any_element()
}

/// Bar and figures. Without known progress the bar only shows activity.
pub fn job_progress(job: &Job, window: &Window, cx: &App) -> AnyElement {
    let view = format::progress(job);
    let id = SharedString::from(format!("progress-{}", job.id));
    let label = match view.fraction {
        Some(_) => format!("{}, {}", view.stage, view.details.join(", ")),
        None => format!("{}, progress unknown", view.stage),
    };
    let bar = Progress::new(id).small().accessibility_label(label);
    v_flex()
        .w_full()
        .gap_2()
        .child(match view.fraction {
            Some(f) => bar.value(f * 100.0),
            // An animation nobody sees would keep the GPU awake.
            None => bar.loading(window.is_visible()),
        })
        .child(
            h_flex()
                .gap_4()
                .flex_wrap()
                .child(view.stage)
                .children(view.details.into_iter().map(|d| dim(d, cx))),
        )
        .into_any_element()
}

/// A selectable list entry that works with the keyboard.
pub fn list_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    content: AnyElement,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let (hover, active, ring) = (theme.accent, theme.sidebar_accent, theme.ring);
    div()
        .id(id)
        .role(Role::ListBoxOption)
        .aria_label(label.into())
        .aria_selected(selected)
        .tab_index(0)
        .w_full()
        .px_2()
        .py(px(6.))
        .rounded(theme.radius)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .when(selected, |this| this.bg(active))
        .when(!selected, |this| this.hover(move |s| s.bg(hover)))
        .focus_visible(move |s| s.border_color(ring))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(content)
        .into_any_element()
}

pub fn toggle(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    change: impl Fn(bool, &mut App) + 'static,
) -> Switch {
    Switch::new(id).small().checked(on).accessibility_label(label).on_change(move |on, _, cx| change(*on, cx))
}

/// One of a few values, picked from a menu.
pub fn choice<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    current: &T,
    options: Vec<(T, SharedString)>,
    select: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let shown = options.iter().find(|(v, _)| v == current).map_or("Choose…".into(), |(_, l)| l.clone());
    let (label, current, select) = (label.into(), current.clone(), Rc::new(select));
    Button::new(id)
        .outline()
        .small()
        .label(shown.clone())
        .dropdown_caret(true)
        .accessibility_label(format!("{label}: {shown}"))
        .dropdown_menu(move |menu, _, _| {
            options.iter().fold(menu, |menu, (value, label)| {
                let (chosen, select) = (value.clone(), select.clone());
                menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(*value == current)
                        .on_click(move |_, window, cx| select(chosen.clone(), window, cx)),
                )
            })
        })
        .into_any_element()
}

type Commit = Rc<dyn Fn(&str, &mut App) -> Result<(), SharedString>>;

/// A text field for a value that lives in the model. It saves on Enter and
/// when it loses the focus, and explains a value it refuses.
#[derive(IntoElement)]
pub struct Field {
    id: SharedString,
    label: SharedString,
    value: SharedString,
    placeholder: SharedString,
    width: f32,
    commit: Commit,
}

impl Field {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        commit: impl Fn(&str, &mut App) -> Result<(), SharedString> + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            placeholder: "".into(),
            width: 200.,
            commit: Rc::new(commit),
        }
    }
    pub fn placeholder(self, text: impl Into<SharedString>) -> Self {
        Self { placeholder: text.into(), ..self }
    }
    pub fn width(self, width: f32) -> Self {
        Self { width, ..self }
    }
}

struct FieldState {
    input: Entity<InputState>,
    /// The model's value when it was last shown here.
    shown: SharedString,
    commit: Commit,
    refused: Option<SharedString>,
    _events: Subscription,
}

impl FieldState {
    fn save(&mut self, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value();
        self.refused = None;
        if value != self.shown {
            match (self.commit.clone())(value.trim(), cx) {
                Ok(()) => self.shown = value,
                Err(reason) => self.refused = Some(reason),
            }
        }
        cx.notify();
    }
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, label, value, placeholder, width, commit } = self;
        let state = window.use_keyed_state(id.clone(), cx, |window, cx| {
            let input = cx
                .new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value.clone()));
            let events = cx.subscribe(&input, |this: &mut FieldState, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.save(cx);
                }
            });
            FieldState { input, shown: value.clone(), commit: commit.clone(), refused: None, _events: events }
        });
        state.update(cx, |state, cx| {
            state.commit = commit;
            // The model changed elsewhere. Keep what is being typed.
            if state.shown != value && !state.input.read(cx).focus_handle(cx).is_focused(window) {
                state.shown = value.clone();
                state.refused = None;
                state.input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        });
        let (input, refused) = {
            let state = state.read(cx);
            (state.input.clone(), state.refused.clone())
        };
        v_flex()
            .w(px(width))
            .gap_1()
            .child(Input::new(&input).id(id).small().aria_label(label))
            .children(refused.map(|r| div().text_sm().text_color(cx.theme().danger).child(r)))
    }
}

/// Parses a number within bounds, or explains them.
pub fn number<T: std::str::FromStr + PartialOrd + std::fmt::Display>(
    text: &str,
    min: T,
    max: T,
) -> Result<T, SharedString> {
    text.parse::<T>()
        .ok()
        .filter(|n| *n >= min && *n <= max)
        .ok_or_else(|| format!("Enter a number from {min} to {max}.").into())
}

/// A share of a whole, for example of the disk cache.
pub fn meter(id: &'static str, label: String, fraction: f64) -> AnyElement {
    div()
        .w(relative(1.))
        .child(Progress::new(id).small().value((fraction * 100.0) as f32).accessibility_label(label))
        .into_any_element()
}

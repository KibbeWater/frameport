//! Colours, type and icons of the app: neutral greys and one teal accent.

use gpui_kit::{
    App, AssetSource, SharedString, Window,
    assets::{Assets, icon_assets},
    component::theme::{Theme, ThemeConfig},
};
use std::{borrow::Cow, rc::Rc};

pub fn init(cx: &mut App) {
    let parse = |text: &str| -> Rc<ThemeConfig> {
        Rc::new(serde_json::from_str(text).expect("the built-in theme is valid"))
    };
    let theme = Theme::global_mut(cx);
    theme.light_theme = parse(include_str!("../assets/theme-light.json"));
    theme.dark_theme = parse(include_str!("../assets/theme-dark.json"));
    follow_system(None, cx);
}

pub fn follow_system(window: Option<&mut Window>, cx: &mut App) {
    Theme::sync_system_appearance(window, cx);
}

icon_assets!(
    Icons,
    [
        ArrowDown,
        ArrowUp,
        ChevronRight,
        CircleCheck,
        CircleDashed,
        CirclePause,
        CircleSlash,
        CircleX,
        Clock,
        Copy,
        Download,
        Film,
        FolderOpen,
        Gauge,
        HardDrive,
        Archive,
        LifeBuoy,
        ListVideo,
        MonitorSmartphone,
        Package,
        Pause,
        Play,
        Plus,
        Radar,
        RefreshCw,
        RotateCcw,
        Search,
        Settings,
        ShieldAlert,
        SlidersHorizontal,
        Trash,
        TriangleAlert,
        Unplug,
        X,
    ]
);

pub const MARK: &str = "frameport/mark.svg";

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path == MARK {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/mark.svg"))));
        }
        match Icons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }
    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut all = Assets.list(path)?;
        all.extend(Icons.list(path)?);
        Ok(all)
    }
}

//! SVG icon element helper (DEV-4).
//!
//! GPUI's `svg()` paints only when the element itself has a text color —
//! parent hover recoloring does not cascade into it — so icons take an
//! explicit token color and interactive feedback lives on the enclosing
//! button (hover background chips).

use gpui::{px, svg, Hsla, SharedString, Styled, Svg};

/// Icon names, kept in sync with `assets/icons/svg/` and `src/assets.rs`.
pub mod name {
    pub const ALERT_TRIANGLE: &str = "alert-triangle";
    pub const APP_WINDOW: &str = "app-window";
    pub const ARCHIVE: &str = "archive";
    pub const CHECK: &str = "check";
    pub const CHEVRON_DOWN: &str = "chevron-down";
    pub const CHEVRON_RIGHT: &str = "chevron-right";
    pub const CHEVRON_UP: &str = "chevron-up";
    pub const CIRCLE: &str = "circle";
    pub const CIRCLE_FILL: &str = "circle-fill";
    pub const CLOUD_DOWNLOAD: &str = "cloud-download";
    pub const CLOUD_UPLOAD: &str = "cloud-upload";
    pub const CORNER_DOWN_RIGHT: &str = "corner-down-right";
    pub const FILE_TEXT: &str = "file-text";
    pub const FILTER: &str = "filter";
    pub const FOLDER: &str = "folder";
    pub const FOLDER_OPEN: &str = "folder-open";
    pub const FOLDER_PLUS: &str = "folder-plus";
    pub const HELIX: &str = "helix";
    pub const HELP_CIRCLE: &str = "help-circle";
    pub const HISTORY: &str = "history";
    pub const IMAGE: &str = "image";
    pub const LOADER: &str = "loader";
    pub const LOCK: &str = "lock";
    pub const MONITOR: &str = "monitor";
    pub const PAPERCLIP: &str = "paperclip";
    pub const PAUSE: &str = "pause";
    pub const PIN: &str = "pin";
    pub const PLUS: &str = "plus";
    pub const SEARCH: &str = "search";
    pub const SETTINGS: &str = "settings";
    pub const SQUARE_TERMINAL: &str = "square-terminal";
    pub const STAR_FILL: &str = "star-fill";
    pub const TRASH: &str = "trash";
    pub const WIFI_OFF: &str = "wifi-off";
    pub const X: &str = "x";
}

/// A square icon at `size` px tinted `color`.
pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/svg/{name}.svg")))
        .w(px(size))
        .h(px(size))
        .text_color(color)
        .flex_shrink_0()
}

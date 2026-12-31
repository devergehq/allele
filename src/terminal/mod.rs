mod diff_peek;
mod grid_element;
pub mod grid_source;
pub mod input_box;
pub mod keymap;
pub(crate) mod last_lines;
pub mod mirror;
pub mod path_decor;
pub mod pty_terminal;
mod put_back;
pub(crate) mod question_menu;
mod terminal_view;

pub use grid_element::TerminalGridElement;
pub use pty_terminal::ShellCommand;
pub(crate) use terminal_view::parse_line_col_suffix;
pub use terminal_view::{
    clamp_font_size, line_height, InitialFocus, TerminalEvent, TerminalView, DEFAULT_FONT_SIZE,
    MAX_FONT_SIZE, MIN_FONT_SIZE,
};

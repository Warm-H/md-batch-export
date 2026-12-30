//! 图形界面模块：Win32 窗口美化、明暗主题、复用控件、四页面视图与弹窗。
pub mod app;
pub mod modals;
pub mod pages;
pub mod theme;
pub mod widgets;
pub mod win32;

pub use app::{App, APP_TITLE};

//! The popup: a pure reducer, a view, and the loop that connects them.

pub mod run;
pub mod state;
pub mod view;

/// The label Lua looks for to toggle the popup; keep in step with prompts.lua.
pub const POPUP_LABEL: &str = "hemlock:prompts";
pub const POPUP_BOUNDS: [f64; 4] = [0.2, 0.15, 0.6, 0.65];

//! The prompts feature: a floating prompt library that pastes into a pane.

use crate::features::{ActionSpec, Feature};

pub const FEATURE: Feature = Feature {
    id: "prompts",
    title: "Prompts",
    lua: include_str!("../../lua/prompts.lua"),
    actions: &[
        ActionSpec { name: "open", default_key: Some("cmd+'") },
        ActionSpec { name: "paste", default_key: None },
    ],
};

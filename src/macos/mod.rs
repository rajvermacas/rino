//! Everything that talks to macOS. The only place `unsafe` is allowed.
#![allow(unsafe_code)]

pub mod ax;
pub mod hud;
pub mod inject;
pub mod review;
pub mod settings;
mod shortcut;
pub mod window;

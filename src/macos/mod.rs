//! Everything that talks to macOS. The only place `unsafe` is allowed.
#![allow(unsafe_code)]

pub mod ax;
pub mod hud;
pub mod inject;
pub mod screen;
pub mod settings;
pub mod window;

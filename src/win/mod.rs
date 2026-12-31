//! Tout ce qui dépend de Windows : WASAPI, icône, menu, fenêtre de détail.

pub mod app;
mod appinfo;
mod detail;
mod hdr;
mod icon;
mod keepalive;
mod loopback;
mod openfiles;
mod options;
mod policy;
mod process;
mod profile;
mod rules;
pub mod upmix_engine;
mod util;
mod wasapi;

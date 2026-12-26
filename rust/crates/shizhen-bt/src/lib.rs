pub mod bencode;
pub mod catalog;
pub mod peer;
pub mod reference;
pub mod storage;
pub mod tracker;
pub mod transfer;

pub use catalog::{MagnetCatalog, MagnetFile, safe_relative_path};
pub use reference::MagnetReference;
pub use transfer::{
    download_magnet, download_magnet_with_config, get_magnet_files, get_magnet_files_with_proxy,
    prepare_magnet,
};

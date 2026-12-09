pub mod backend;
pub mod cache;
pub mod config;
pub mod confirm;
pub mod router;
pub mod stack;

pub use stack::StoreStack;

/// A helper program installed beside this executable (enclo's libexec
/// directory, or a build tree), else the bare name for a PATH lookup.
pub fn helper(name: &str) -> std::path::PathBuf {
    std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
}

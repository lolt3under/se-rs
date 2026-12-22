#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod unsupported;

#[cfg(target_os = "macos")]
pub use macos::{WatchEvent, run_watch_loop};
#[cfg(not(target_os = "macos"))]
pub use unsupported::{WatchEvent, run_watch_loop};

#[cfg(unix)]
mod attributes;
#[cfg(unix)]
pub use attributes::copy_extended_attributes;

#[cfg(not(unix))]
pub fn copy_extended_attributes(_: &std::fs::File, _: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

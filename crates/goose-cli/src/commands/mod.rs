pub mod configure;
pub mod doctor;
pub mod gateway;
pub mod info;
pub mod plugin;
pub mod recipe;
#[cfg(feature = "roaming")]
pub mod roam;
#[cfg(feature = "roaming")]
pub mod roam_client;
#[cfg(feature = "roaming")]
pub mod roam_full_bridge;
#[cfg(feature = "roaming")]
pub mod roam_proxy;
#[cfg(feature = "scheduler")]
pub mod schedule;
pub mod session;
pub mod skills;
pub mod term;
#[cfg(feature = "update")]
pub mod update;

fn write_complete_backup(path: &std::path::Path, data: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;

    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(data.as_bytes())?;
    file.persist_noclobber(path)
        .with_context(|| format!("Failed to save a new backup at {}", path.display()))?;
    Ok(())
}

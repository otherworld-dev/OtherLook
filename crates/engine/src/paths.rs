use std::path::PathBuf;

/// `OTHERLOOK_DB` if set, else `<data dir>/OtherLook/otherlook.db`.
pub fn default_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("OTHERLOOK_DB") {
        return PathBuf::from(p);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("OtherLook")
        .join("otherlook.db")
}

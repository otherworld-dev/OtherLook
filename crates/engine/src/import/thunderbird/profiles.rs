//! Find Thunderbird profiles on this machine.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Result;

/// One Thunderbird profile folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TbProfile {
    pub name: String,
    pub path: PathBuf,
    pub is_default: bool,
}

/// Folders that can hold a `profiles.ini`, for this platform.
pub fn roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    if let Some(c) = dirs::config_dir() {
        out.push(c.join("Thunderbird"));
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = dirs::home_dir() {
        out.push(h.join("Library").join("Thunderbird"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(h) = dirs::home_dir() {
        out.push(h.join(".thunderbird"));
        out.push(h.join("snap/thunderbird/common/.thunderbird"));
        out.push(h.join(".var/app/org.mozilla.Thunderbird/.thunderbird"));
    }
    out
}

/// A folder is a profile when it holds a `prefs.js`.
pub fn is_profile(dir: &Path) -> bool {
    dir.join("prefs.js").is_file()
}

/// Every profile under the usual roots, without duplicates, defaults first.
pub fn find_profiles() -> Vec<TbProfile> {
    let mut found: Vec<TbProfile> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for root in roots().into_iter().filter(|r| r.is_dir()) {
        let Ok(list) = profiles_in(&root) else { continue };
        for p in list {
            let canon = std::fs::canonicalize(&p.path).unwrap_or_else(|_| p.path.clone());
            if !seen.contains(&canon) {
                seen.push(canon);
                found.push(p);
            }
        }
    }
    found.sort_by_key(|p| !p.is_default);
    found
}

/// The profiles listed by one root's `profiles.ini` that have a `prefs.js`.
pub fn profiles_in(root: &Path) -> Result<Vec<TbProfile>> {
    let ini = match std::fs::read_to_string(root.join("profiles.ini")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    // The per-install default wins over the old `Default=1` flag.
    let install_defaults: Vec<PathBuf> = std::fs::read_to_string(root.join("installs.ini"))
        .map(|s| {
            parse_ini(&s)
                .iter()
                .filter_map(|(_, kv)| get(kv, "Default"))
                .map(|p| resolve(root, p))
                .collect()
        })
        .unwrap_or_default();

    let mut out = Vec::new();
    for (section, kv) in parse_ini(&ini) {
        if !section.to_ascii_lowercase().starts_with("profile") {
            continue;
        }
        let Some(raw) = get(&kv, "Path") else { continue };
        let path = if get(&kv, "IsRelative") == Some("0") {
            PathBuf::from(raw)
        } else {
            resolve(root, raw)
        };
        if !is_profile(&path) {
            continue;
        }
        let is_default = if install_defaults.is_empty() {
            get(&kv, "Default") == Some("1")
        } else {
            install_defaults.contains(&path)
        };
        out.push(TbProfile {
            name: get(&kv, "Name").unwrap_or(raw).to_string(),
            path,
            is_default,
        });
    }
    out.sort_by_key(|p| !p.is_default);
    Ok(out)
}

/// A profile path from an ini file: absolute as is, otherwise below `root`.
fn resolve(root: &Path, p: &str) -> PathBuf {
    if Path::new(p).is_absolute() {
        return PathBuf::from(p);
    }
    p.split('/').filter(|s| !s.is_empty()).fold(root.to_path_buf(), |acc, c| acc.join(c))
}

fn get<'a>(kv: &'a [(String, String)], key: &str) -> Option<&'a str> {
    kv.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
}

/// Sections in file order, each with its `key=value` pairs.
fn parse_ini(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((name.trim().to_string(), Vec::new()));
        } else if let (Some((_, kv)), Some((k, v))) = (out.last_mut(), line.split_once('=')) {
            kv.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn profile(root: &Path, rel: &str) -> PathBuf {
        let dir = rel.split('/').fold(root.to_path_buf(), |a, c| a.join(c));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("prefs.js"), "// fixture\r\n").unwrap();
        dir
    }

    #[test]
    fn relative_and_absolute_profiles() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("prefs.js"), "").unwrap();
        let rel = profile(root.path(), "Profiles/abc.default");
        let ini = format!(
            "[General]\r\nVersion=2\r\n\r\n[Profile0]\r\nName=default\r\nIsRelative=1\r\nPath=Profiles/abc.default\r\n\r\n[Profile1]\r\nName=other\r\nIsRelative=0\r\nPath={}\r\n",
            other.path().display()
        );
        fs::write(root.path().join("profiles.ini"), ini).unwrap();
        let list = profiles_in(root.path()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "default");
        assert_eq!(list[0].path, rel);
        assert_eq!(list[1].name, "other");
        assert_eq!(list[1].path, other.path());
    }

    #[test]
    fn default_from_installs_ini() {
        let root = tempfile::tempdir().unwrap();
        profile(root.path(), "Profiles/abc.default");
        profile(root.path(), "Profiles/xyz.release");
        let ini = "[Profile0]\nName=first\nIsRelative=1\nPath=Profiles/xyz.release\nDefault=1\n\n[Profile1]\nName=second\nIsRelative=1\nPath=Profiles/abc.default\n";
        fs::write(root.path().join("profiles.ini"), ini).unwrap();

        let list = profiles_in(root.path()).unwrap();
        assert!(list.iter().find(|p| p.name == "first").unwrap().is_default);
        assert!(!list.iter().find(|p| p.name == "second").unwrap().is_default);

        fs::write(root.path().join("installs.ini"), "[ABCDEF]\nDefault=Profiles/abc.default\nLocked=1\n").unwrap();
        let list = profiles_in(root.path()).unwrap();
        assert!(list.iter().find(|p| p.name == "second").unwrap().is_default);
        assert!(!list.iter().find(|p| p.name == "first").unwrap().is_default);
        assert_eq!(list[0].name, "second");
    }

    #[test]
    fn skips_profiles_without_prefs() {
        let root = tempfile::tempdir().unwrap();
        profile(root.path(), "Profiles/abc.default");
        fs::create_dir_all(root.path().join("Profiles").join("empty.one")).unwrap();
        let ini = "[Profile0]\nName=default\nIsRelative=1\nPath=Profiles/abc.default\n\n[Profile1]\nName=empty\nIsRelative=1\nPath=Profiles/empty.one\n";
        fs::write(root.path().join("profiles.ini"), ini).unwrap();
        let list = profiles_in(root.path()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "default");
    }

    #[test]
    fn relative_profile_with_spaces_and_accents() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Zo\u{eb} Example").join("App Data");
        let dir = profile(&root, "Profiles/my profile.default");
        fs::write(
            root.join("profiles.ini"),
            "[Profile0]\nName=Example profile\nIsRelative=1\nPath=Profiles/my profile.default\n",
        )
        .unwrap();
        let list = profiles_in(&root).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, dir);
        assert_eq!(list[0].name, "Example profile");
    }

    #[test]
    fn missing_root_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(profiles_in(&tmp.path().join("nope")).unwrap().is_empty());
    }
}

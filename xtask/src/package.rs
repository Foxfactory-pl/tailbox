//! Pure checks for `cargo xtask package` (the process-spawning part lives in `main.rs`).

/// The version of the newest `<release>` in `AppStream` metainfo XML (the first one listed).
pub(crate) fn latest_release_version(metainfo: &str) -> Option<String> {
    let start = metainfo.find("<release ")?;
    let tag = &metainfo[start..metainfo[start..].find('>').map(|e| start + e)?];
    let v = tag.split("version=\"").nth(1)?;
    Some(v.split('"').next()?.to_owned())
}

/// The `version` of the `[workspace.package]` table.
pub(crate) fn workspace_version(cargo_toml: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(cargo_toml).ok()?;
    doc.get("workspace")?
        .get("package")?
        .get("version")?
        .as_str()
        .map(str::to_owned)
}

/// Problems with the packaging files (empty when consistent): the metainfo release matches the
/// workspace version, and the files the Flatpak manifest installs are the ones the `.deb` does.
pub(crate) fn check_consistency(
    workspace_toml: &str,
    metainfo: &str,
    flatpak: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    match (
        workspace_version(workspace_toml),
        latest_release_version(metainfo),
    ) {
        (Some(w), Some(r)) if w == r => {}
        (Some(w), Some(r)) => problems.push(format!(
            "metainfo lists release {r} first but the workspace version is {w}"
        )),
        (None, _) => problems.push("no workspace version in Cargo.toml".into()),
        (_, None) => problems.push("no <release> in the metainfo".into()),
    }
    for needle in [
        "pl.foxfactory.Tailbox.desktop",
        "pl.foxfactory.Tailbox.metainfo.xml",
        "pl.foxfactory.Tailbox.png",
        "cargo-sources.json",
    ] {
        if !flatpak.contains(needle) {
            problems.push(format!("the Flatpak manifest does not mention {needle}"));
        }
    }
    problems
}

/// Crates of `Cargo.lock` (registry packages) whose checksum is missing from the committed
/// `cargo-sources.json`: the Flatpak sources are out of date after a dependency change.
/// Regenerate with `packaging/flatpak/generate-sources.sh`.
pub(crate) fn stale_flatpak_sources(cargo_lock: &str, sources: &str) -> Vec<String> {
    let Ok(lock) = toml::from_str::<toml::Table>(cargo_lock) else {
        return vec!["Cargo.lock does not parse".into()];
    };
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut missing = Vec::new();
    for p in packages {
        let field = |k: &str| p.get(k).and_then(toml::Value::as_str);
        let (Some(name), Some(version), Some(source), Some(sum)) = (
            field("name"),
            field("version"),
            field("source"),
            field("checksum"),
        ) else {
            continue;
        };
        if source.starts_with("registry+") && !sources.contains(sum) {
            missing.push(format!("{name} {version}"));
        }
    }
    missing
}

/// The newest `tailbox_*.deb` among `(file name, modification time)` entries of `target/debian`
/// (cargo-deb names it `tailbox_<version>-<revision>_<arch>.deb`).
pub(crate) fn newest_deb<T: Ord + Copy>(entries: &[(String, T)]) -> Option<&str> {
    entries
        .iter()
        .filter(|(name, _)| {
            name.starts_with("tailbox_")
                && std::path::Path::new(name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("deb"))
        })
        .max_by_key(|(_, modified)| *modified)
        .map(|(name, _)| name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_newest_tailbox_deb() {
        let e = |n: &str, t: u32| (n.to_owned(), t);
        let entries = [
            e("tailbox_0.1.0-1_amd64.deb", 1),
            e("tailbox_0.2.0-1_amd64.deb", 3),
            e("other_9.9.9_amd64.deb", 9),
            e("tailbox_0.3.0-1_amd64.deb.tmp", 8),
        ];
        assert_eq!(newest_deb(&entries), Some("tailbox_0.2.0-1_amd64.deb"));
        assert_eq!(newest_deb::<u32>(&[]), None);
    }

    const META: &str = r#"<releases><release version="0.2.0" date="2026-01-01"/><release version="0.1.0"/></releases>"#;

    #[test]
    fn newest_release_is_first() {
        assert_eq!(latest_release_version(META).as_deref(), Some("0.2.0"));
        assert_eq!(latest_release_version("<component/>"), None);
        assert_eq!(latest_release_version("<release date=\"x\"/>"), None);
    }

    #[test]
    fn reads_the_workspace_version() {
        let t = "[workspace.package]\nversion = \"0.2.0\"\n";
        assert_eq!(workspace_version(t).as_deref(), Some("0.2.0"));
        assert_eq!(workspace_version("[package]\nversion = \"1\""), None);
        assert_eq!(workspace_version("not toml ["), None);
    }

    #[test]
    fn flatpak_sources_follow_the_lockfile() {
        let lock = "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\
                    source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
                    checksum = \"abc123\"\n\n[[package]]\nname = \"tailbox\"\nversion = \"0.1.0\"\n";
        assert_eq!(
            stale_flatpak_sources(lock, "... \"sha256\": \"abc123\" ..."),
            Vec::<String>::new()
        );
        assert_eq!(stale_flatpak_sources(lock, "[]"), ["a 1.0.0"]);
        assert_eq!(
            stale_flatpak_sources("not toml [", ""),
            ["Cargo.lock does not parse"]
        );
    }

    #[test]
    fn consistency() {
        let t = "[workspace.package]\nversion = \"0.2.0\"\n";
        let fp = "pl.foxfactory.Tailbox.desktop pl.foxfactory.Tailbox.metainfo.xml \
                  pl.foxfactory.Tailbox.png cargo-sources.json";
        assert_eq!(check_consistency(t, META, fp), Vec::<String>::new());
        let old = "[workspace.package]\nversion = \"0.3.0\"\n";
        assert_eq!(check_consistency(old, META, fp).len(), 1);
        assert_eq!(check_consistency(t, "<c/>", fp).len(), 1);
        assert_eq!(check_consistency("", META, "").len(), 5);
    }
}

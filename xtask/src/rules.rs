//! Pure, unit-tested checks used by `cargo xtask ci`.

use std::collections::BTreeMap;

/// Allowed internal dependencies per crate (DESIGN.md §2.2). `None` = unrestricted.
fn allowed(krate: &str) -> Option<&'static [&'static str]> {
    match krate {
        "tailbox-core" => Some(&[]),
        "tailbox-mime" | "tailbox-store" | "tailbox-auth" => Some(&["tailbox-core"]),
        "tailbox-sync" => Some(&["tailbox-core", "tailbox-mime"]),
        _ => None,
    }
}

/// Extracts the names of internal (`tailbox-*`) crates a manifest depends on,
/// from `[dependencies]` and `[build-dependencies]` (dev-dependencies are exempt).
pub(crate) fn internal_deps(manifest: &str) -> Result<Vec<String>, String> {
    let table: toml::Table = manifest.parse().map_err(|e| format!("invalid TOML: {e}"))?;
    let mut out = Vec::new();
    for section in ["dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(section).and_then(toml::Value::as_table) {
            out.extend(deps.keys().filter(|k| k.starts_with("tailbox-")).cloned());
        }
    }
    out.sort();
    Ok(out)
}

/// Checks every `(crate, internal deps)` pair against the dependency rule and
/// returns one human-readable violation per offending edge.
pub(crate) fn check_dependency_rule(graph: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut violations = Vec::new();
    for (krate, deps) in graph {
        let Some(ok) = allowed(krate) else { continue };
        for dep in deps {
            if !ok.contains(&dep.as_str()) {
                violations.push(format!("{krate} must not depend on {dep}"));
            }
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        edges
            .iter()
            .map(|(k, d)| ((*k).to_owned(), d.iter().map(|s| (*s).to_owned()).collect()))
            .collect()
    }

    #[test]
    fn valid_graph_has_no_violations() {
        let g = graph(&[
            ("tailbox-core", &[]),
            ("tailbox-mime", &["tailbox-core"]),
            ("tailbox-sync", &["tailbox-core", "tailbox-mime"]),
            (
                "tailbox",
                &["tailbox-core", "tailbox-sync", "tailbox-store"],
            ),
        ]);
        assert_eq!(check_dependency_rule(&g), Vec::<String>::new());
    }

    #[test]
    fn core_depending_on_anything_is_rejected() {
        let g = graph(&[("tailbox-core", &["tailbox-mime"])]);
        assert_eq!(
            check_dependency_rule(&g),
            ["tailbox-core must not depend on tailbox-mime"]
        );
    }

    #[test]
    fn sync_must_not_use_store_directly() {
        let g = graph(&[("tailbox-sync", &["tailbox-store"])]);
        assert_eq!(check_dependency_rule(&g).len(), 1);
    }

    #[test]
    fn leaf_crates_only_see_core() {
        let g = graph(&[
            ("tailbox-store", &["tailbox-auth"]),
            ("tailbox-auth", &["tailbox-core"]),
        ]);
        assert_eq!(
            check_dependency_rule(&g),
            ["tailbox-store must not depend on tailbox-auth"]
        );
    }

    #[test]
    fn internal_deps_reads_dependencies_and_ignores_dev() {
        let m = r#"
            [dependencies]
            tailbox-core.workspace = true
            serde = "1"
            [build-dependencies]
            tailbox-mime = { path = "x" }
            [dev-dependencies]
            tailbox-store = { path = "y" }
        "#;
        assert_eq!(internal_deps(m).unwrap(), ["tailbox-core", "tailbox-mime"]);
    }

    #[test]
    fn internal_deps_handles_missing_sections_and_bad_toml() {
        assert_eq!(
            internal_deps("[package]\nname = \"x\"").unwrap(),
            Vec::<String>::new()
        );
        assert!(internal_deps("not = [valid").is_err());
    }
}

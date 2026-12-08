//! Helpers for `--bench-startup`: memory use of the running process.

/// Resident set size in kB from the text of `/proc/self/status`.
///
/// ```
/// use tailbox::bench::parse_vm_rss_kb;
/// assert_eq!(parse_vm_rss_kb("Name:\ttailbox\nVmRSS:\t  41234 kB\n"), Some(41234));
/// assert_eq!(parse_vm_rss_kb("nothing"), None);
/// ```
pub fn parse_vm_rss_kb(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// The one-line report printed by `--bench-startup`.
///
/// ```
/// use tailbox::bench::report;
/// assert_eq!(report(212, Some(40_960)), "startup: first populated list in 212 ms, RSS 40.0 MB");
/// assert_eq!(report(5, None), "startup: first populated list in 5 ms, RSS unknown");
/// ```
pub fn report(first_list_ms: u128, rss_kb: Option<u64>) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let rss = rss_kb.map_or_else(
        || "unknown".to_owned(),
        |kb| format!("{:.1} MB", kb as f64 / 1024.0),
    );
    format!("startup: first populated list in {first_list_ms} ms, RSS {rss}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_parsing_edge_cases() {
        assert_eq!(parse_vm_rss_kb("VmRSS: x kB"), None);
        assert_eq!(parse_vm_rss_kb("VmRSS:\t7 kB\nVmSwap: 0 kB"), Some(7));
    }

    #[test]
    fn report_formats_megabytes() {
        assert!(report(1, Some(51_200)).ends_with("RSS 50.0 MB"));
    }
}

use super::*;

fn tags(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn exempt_download_ignores_rule_tags_only() {
    let b = tags(&["wifi_only", "schedule", "storage_full", "vpn_required"]);
    assert_eq!(effective_blocked(false, &b), b);
    assert_eq!(effective_blocked(true, &b), tags(&["storage_full", "vpn_required"]));
}

#[test]
fn seed_metered_never_reaches_downloads() {
    assert_eq!(download_tags(&tags(&["seed_metered", "battery"])), tags(&["battery"]));
}

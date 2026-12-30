//! Cross-field invariants and role checks for federation operator settings.

use super::{Paths, Settings};

/// Check relationships after all individual values have passed range checks.
pub(super) fn validate(s: &Settings) -> Result<(), String> {
    if s.federation_retry_initial_ms > s.federation_retry_max_ms {
        return Err("federation_retry_initial_ms exceeds federation_retry_max_ms".into());
    }
    if s.federation_retry_initial_ms >= s.federation_ttl_s * 1000 {
        return Err("federation_retry_initial_ms must fit within federation_ttl_s".into());
    }
    if s.federation_queue_agent > s.federation_queue_peer
        || s.federation_queue_peer > s.federation_queue_hub
    {
        return Err(
            "require federation_queue_agent <= federation_queue_peer <= federation_queue_hub"
                .into(),
        );
    }
    if s.federation_peer_per_minute > s.federation_hub_per_minute {
        return Err("federation_peer_per_minute exceeds federation_hub_per_minute".into());
    }
    if s.federation_peer_burst > s.federation_hub_burst {
        return Err("federation_peer_burst exceeds federation_hub_burst".into());
    }
    Ok(())
}

/// Only change settings owned by the role of this local profile.
pub(super) fn role(paths: &Paths, s: &Settings, key: &str) -> Result<(), String> {
    if key == "spoke_buffer_ms" && !crate::spoke::configured(&paths.home) {
        return Err("spoke_buffer_ms requires a local federation spoke".into());
    }
    if key.starts_with("federation_")
        && (!s.hub.is_empty() || crate::spoke::configured(&paths.home))
    {
        return Err("federation policy requires a local hub".into());
    }
    Ok(())
}

/// Return a bounded exponential delay including independent random jitter.
/// The outbox deadline remains authoritative even after reconfiguration.
pub(crate) fn retry_ms(s: &Settings, attempt: u32) -> i64 {
    let base = (s.federation_retry_initial_ms << attempt.min(4)).min(s.federation_retry_max_ms);
    let room = (s.federation_retry_max_ms - base + 1).min(base / 2);
    base + i64::from(rand::random::<u16>()) % room
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{load, run, set};
    use std::{fs, future::ready};

    #[test]
    fn invalid_changes_leave_settings_intact() {
        let mut s = Settings::default();
        for (key, value) in [
            ("federation_ttl_s", "1"),
            ("federation_ttl_s", "240s"),
            ("federation_queue_peer", "7"),
            ("federation_queue_hub", "127"),
            ("federation_hub_burst", "9"),
            ("federation_hub_per_minute", "29"),
            ("federation_retry_max_ms", "999"),
            ("federation_retry_initial_ms", "1000.0"),
            ("spoke_buffer_ms", "18446744073709551616"),
        ] {
            assert!(set(&mut s, key, value).is_err());
            assert_eq!(s, Settings::default());
        }
        set(&mut s, "federation_retry_initial_ms", "250").unwrap();
        set(&mut s, "federation_retry_max_ms", "250").unwrap();
        set(&mut s, "federation_ttl_s", "1").unwrap();
        assert_eq!(retry_ms(&s, u32::MAX), 250);
        for attempt in 0..10 {
            let base = 1000_i64 << attempt.min(4);
            assert!((base..base + base / 2).contains(&retry_ms(&Settings::default(), attempt)));
        }
    }

    #[tokio::test]
    async fn overrides_reload_unset_and_role_isolation() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(not(windows))]
        let home = dir.path().to_owned();
        #[cfg(windows)]
        let home = {
            let home = dir.path().join("home");
            crate::windows_store::ensure_directory(&home).unwrap();
            home
        };
        let p = Paths {
            config: home.join("config.json"),
            home,
            ..Default::default()
        };
        fs::write(&p.config, r#"{"keep_hours":7}"#).unwrap();
        let mut calls = 0;
        for (args, rc, count) in [
            (vec!["set", "federation_queue_peer", "16"], 0, 1),
            (vec!["set", "federation_queue_peer", "4"], 1, 1),
            (vec!["set", "spoke_buffer_ms", "2000"], 1, 1),
            (vec!["unset", "federation_queue_peer"], 0, 2),
            (vec!["set", "federation_queue_peer", "16"], 1, 2),
            (vec!["set", "spoke_buffer_ms", "2000"], 0, 2),
        ] {
            if calls == 2 && !p.home.join("spoke").exists() {
                #[cfg(not(windows))]
                fs::write(p.home.join("spoke"), "").unwrap();
                #[cfg(windows)]
                {
                    // The fixture explicitly transitions this home from the generic
                    // Windows settings path to storage created for a private spoke.
                    let config = fs::read(&p.config).unwrap();
                    fs::remove_file(&p.config).unwrap();
                    crate::windows_store::replace(&p.home, "config.json", &config).unwrap();
                    crate::windows_store::create_or_read(&p.home, "spoke", b"", 0).unwrap();
                }
            }
            let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            let mut reload = || {
                calls += 1;
                ready(Ok(()))
            };
            assert_eq!(
                run(
                    &args,
                    &p,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    Some(&mut reload)
                )
                .await,
                rc
            );
            assert_eq!(calls, count);
            let loaded = load(&p.config).unwrap();
            assert_eq!(loaded.keep_hours, 7);
            assert_eq!(
                loaded.federation_queue_peer,
                if count == 1 { 16 } else { 128 }
            );
        }
        assert_eq!(
            fs::read_to_string(p.config).unwrap(),
            "{\n  \"keep_hours\": 7,\n  \"spoke_buffer_ms\": 2000\n}\n"
        );
    }
}

pub mod inspector;
mod registry;
mod scanner;

pub use inspector::{
    git_init_repo, git_repo_status, open_in_file_explorer, parse_git_status_porcelain_v2,
    GitRepoStatus,
};

pub use crate::fs_util::default_verity_home;
pub(crate) use registry::try_load_archived_session_ids_from;
pub use registry::{
    default_projects_store_path, default_session_meta_path, delete_session_file_with_root,
    derive_project_id, load_archived_session_ids_from, load_or_init_projects,
    normalize_project_path, project_from_path, set_session_archived_at, validate_project_dir,
    PiProject, PiSessionSummary, ProjectRegistry, SessionMetaStore,
};
pub use scanner::{
    default_pi_sessions_root, encode_pi_session_dir_name, merge_live_and_disk_sessions,
    merge_live_sessions_and_disk, parse_jsonl_session_file, scan_project_sessions_with_archived,
    scan_project_sessions_with_root_and_archived,
};

#[cfg(test)]
use scanner::updated_at_sort_key;
#[cfg(test)]
use std::collections::HashSet;
#[cfg(test)]
use std::fs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;

    #[test]
    fn startup_preserves_malformed_projects_and_initializes_missing_projects() {
        let root = unique_temp_dir("registry-recovery");
        let project = root.join("default-project");
        fs::create_dir_all(&project).unwrap();
        let store_path = root.join("projects.json");

        let missing = load_or_init_projects(&store_path, &project);
        assert_eq!(missing.projects.len(), 1);
        assert_eq!(missing.active_project().unwrap().name, "default-project");
        assert_eq!(ProjectRegistry::load(&store_path).unwrap(), missing);

        let corrupt = b"{malformed projects";
        fs::write(&store_path, corrupt).unwrap();
        let recovered = load_or_init_projects(&store_path, &project);
        assert_eq!(recovered, missing);
        assert_eq!(ProjectRegistry::load(&store_path).unwrap(), missing);

        let backups: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .strip_prefix("projects.json.corrupt-")
                    .is_some_and(|suffix| suffix.parse::<u128>().is_ok())
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), corrupt);

        fs::write(&store_path, corrupt).unwrap();
        assert!(recovered.save_atomic(&store_path).is_err());
        assert_eq!(fs::read(&store_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn startup_io_error_does_not_quarantine_and_refuses_degraded_overwrite() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_temp_dir("io-error-degraded");
        let proj_a = root.join("alpha");
        let proj_b = root.join("beta");
        let default_proj = root.join("fallback");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::create_dir_all(&default_proj).unwrap();
        let store_path = root.join("projects.json");

        let mut initial = load_or_init_projects(&store_path, &proj_a);
        initial.add_project(&proj_b).unwrap();
        initial.save_atomic(&store_path).unwrap();
        let saved_bytes = fs::read(&store_path).unwrap();

        // Simulate transient PermissionDenied at startup (only effective for non-root).
        fs::set_permissions(&store_path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&store_path).is_err() {
            let mut degraded = load_or_init_projects(&store_path, &default_proj);
            assert_eq!(degraded.projects.len(), 1);
            assert_eq!(degraded.projects[0].name, "fallback");

            // Must NOT quarantine on I/O error.
            let backups: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("projects.json.corrupt-"))
                .collect();
            assert!(backups.is_empty(), "must not quarantine on I/O error");

            // Restore read permissions; degraded registry must still refuse to clobber disk.
            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
            let err = degraded.save_atomic(&store_path).unwrap_err();
            assert!(err.contains("degraded startup read"), "{err}");
            assert_eq!(fs::read(&store_path).unwrap(), saved_bytes);

            // Deleting a degraded store and recreating via save_atomic clears the degraded flag.
            fs::remove_file(&store_path).unwrap();
            degraded.save_atomic(&store_path).unwrap();
            degraded.save_atomic(&store_path).unwrap();

            // Restore original store bytes and verify a clean reload recovers both projects.
            fs::write(&store_path, &saved_bytes).unwrap();
            let reloaded = load_or_init_projects(&store_path, &default_proj);
            assert_eq!(reloaded.projects.len(), 2);
            degraded.projects = reloaded.projects.clone();
            reloaded.save_atomic(&store_path).unwrap();
        } else {
            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_update_quarantines_malformed_session_metadata() {
        let root = unique_temp_dir("corrupt-session-meta");
        let meta_path = root.join("session-meta.json");
        let corrupt = b"{malformed session meta";
        fs::write(&meta_path, corrupt).unwrap();

        set_session_archived_at(&meta_path, "session-a", true).unwrap();
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        assert_eq!(
            metadata,
            serde_json::json!({"archivedSessionIds": ["session-a"]})
        );

        let backups: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                name.to_string_lossy()
                    .strip_prefix("session-meta.json.corrupt-")
                    .is_some_and(|suffix| suffix.parse::<u128>().is_ok())
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(root.join(&backups[0])).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_update_refuses_to_write_when_session_metadata_cannot_be_quarantined() {
        let root = unique_temp_dir("blocked-session-meta-backup");
        // The original name fits within 255 characters, but the quarantine suffix exceeds it.
        let meta_path = root.join(format!("{}-session-meta.json", "a".repeat(222)));
        let corrupt = b"{malformed session meta";
        fs::write(&meta_path, corrupt).unwrap();

        let error = set_session_archived_at(&meta_path, "session-a", true).unwrap_err();
        assert!(error.contains("failed to parse session meta"), "{error}");
        assert!(error.contains("Could not preserve session meta"), "{error}");
        assert_eq!(fs::read(&meta_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_deduplicates_switches_and_removes_projects() {
        let root = unique_temp_dir("registry");
        let store_path = root.join("projects.json");
        let proj_a = root.join("alpha");
        let proj_b = root.join("beta");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let mut reg = load_or_init_projects(&store_path, &proj_a);
        assert_eq!(reg.projects.len(), 1);
        assert_eq!(reg.projects[0].name, "alpha");
        assert!(store_path.is_file());

        // Adding the same project again (even via non-canonical path) deduplicates.
        let non_canonical_a = proj_a.join(".").join("../alpha");
        let added_a = reg.add_project(&non_canonical_a).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(reg.projects.len(), 1);
        assert_eq!(added_a.id, reg.projects[0].id);

        // Adding a second project persists both and activates beta.
        let added_b = reg.add_project(&proj_b).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(reg.projects.len(), 2);
        assert_eq!(
            reg.active_project_path.as_deref(),
            Some(added_b.path.as_str())
        );

        // Non-existent directory is rejected.
        assert!(reg.add_project(&root.join("does-not-exist")).is_err());

        // Switching active project persists across reload.
        let switched = reg.set_active_project(&proj_a).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(switched.id, added_a.id);
        assert_eq!(
            reg.active_project_path.as_deref(),
            Some(added_a.path.as_str())
        );
        let mut reloaded = ProjectRegistry::load(&store_path).unwrap();
        assert_eq!(
            reloaded.active_project_path.as_deref(),
            Some(added_a.path.as_str())
        );

        // Removing the active project switches active to the remaining project (beta).
        let (_, _, next_active) = reloaded.remove_project(&proj_a).unwrap();
        reloaded.save_atomic(&store_path).unwrap();
        assert_eq!(reloaded.projects.len(), 1);
        assert_eq!(
            next_active.as_ref().map(|p| p.id.as_str()),
            Some(added_b.id.as_str())
        );
        assert_eq!(
            reloaded.active_project_path.as_deref(),
            Some(added_b.path.as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn derives_distinct_deterministic_ids_for_same_basename_paths() {
        let root = unique_temp_dir("ids");
        let a = root.join("one").join("app");
        let b = root.join("two").join("app");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();

        let id_a1 = derive_project_id(&fs::canonicalize(&a).unwrap());
        let id_a2 = derive_project_id(&fs::canonicalize(&a).unwrap());
        let id_b = derive_project_id(&fs::canonicalize(&b).unwrap());

        assert_eq!(id_a1, id_a2);
        assert_ne!(id_a1, id_b);
        assert!(id_a1.starts_with("proj-app-"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_pi_disk_sessions_from_encoded_and_local_dirs_and_merges_live() {
        let root = unique_temp_dir("scanner");
        let proj = root.join("my-repo");
        let other_proj = root.join("my").join("repo");
        let pi_sessions_root = root.join("pi-sessions");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&other_proj).unwrap();

        let canon_proj = fs::canonicalize(&proj).unwrap();
        let canon_other = fs::canonicalize(&other_proj).unwrap();

        // 1. Encoded Pi agent sessions subdir
        let encoded_dir = pi_sessions_root.join(encode_pi_session_dir_name(&canon_proj));
        fs::create_dir_all(&encoded_dir).unwrap();
        let s1_path = encoded_dir.join("2026-11-20_sess-1.jsonl");
        fs::write(
            &s1_path,
            format!(
                concat!(
                    r#"{{"type":"session","version":3,"id":"sess-1","timestamp":"2026-11-20T10:00:00Z","cwd":{}}}"#,
                    "\n",
                    r#"{{"type":"message","id":"m1","timestamp":"2026-11-20T10:01:00Z","message":{{"role":"user","content":"hi"}}}}"#,
                    "\n",
                    r#"{{"type":"session_info","name":"Auth Refactor","timestamp":"2026-11-20T10:02:00Z"}}"#,
                    "\n"
                ),
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        // 2. Project-local .pi/sessions/
        let local_sessions = canon_proj.join(".pi").join("sessions");
        fs::create_dir_all(&local_sessions).unwrap();
        let s2_path = local_sessions.join("local-2.jsonl");
        fs::write(
            &s2_path,
            format!(
                r#"{{"type":"session","id":"sess-2","name":"Local Scratch","timestamp":"2026-11-21T12:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        // 3. Another project's session in pi_sessions_root must NOT be included
        let other_encoded = pi_sessions_root.join(encode_pi_session_dir_name(&canon_other));
        assert_eq!(other_encoded, encoded_dir);
        fs::write(
            other_encoded.join("other.jsonl"),
            format!(
                r#"{{"type":"session","id":"sess-other","name":"Other","timestamp":"2026-11-22T00:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_other.to_string_lossy())
            ),
        )
        .unwrap();

        // 4. Sibling dir (e.g. symlink alias) must still be scanned even when encoded_dir has sessions.
        let alias_dir = pi_sessions_root.join("--alias-my-repo--");
        fs::create_dir_all(&alias_dir).unwrap();
        fs::write(
            alias_dir.join("alias-3.jsonl"),
            format!(
                r#"{{"type":"session","id":"sess-alias","name":"Alias Session","timestamp":"2026-11-19T08:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        let scanned = scan_project_sessions_with_root_and_archived(
            "proj-1",
            &canon_proj,
            Some(&pi_sessions_root),
            &HashSet::new(),
        );
        assert_eq!(scanned.len(), 3);
        assert_eq!(scanned[0].id, "sess-2");
        assert_eq!(scanned[0].name, "Local Scratch");
        assert_eq!(scanned[1].id, "sess-1");
        assert_eq!(scanned[1].name, "Auth Refactor");
        assert_eq!(scanned[1].message_count, 1);
        assert_eq!(scanned[2].id, "sess-alias");

        // Merging live session deduplicates by ID/path and puts live session first.
        let live = PiSessionSummary {
            id: "sess-1".to_string(),
            project_id: "proj-1".to_string(),
            name: "Auth Refactor (Live)".to_string(),
            path: s1_path.to_string_lossy().to_string(),
            updated_at: "Just now".to_string(),
            message_count: 3,
            parent_session_id: None,
            archived: false,
        };
        let merged = merge_live_and_disk_sessions(scanned, Some(live));
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, "sess-1");
        assert_eq!(merged[0].name, "Auth Refactor (Live)");
        assert_eq!(merged[1].id, "sess-2");
        assert_eq!(merged[2].id, "sess-alias");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_archived_session_ids_and_tags_scanned_sessions() {
        let root = unique_temp_dir("archive-meta");
        let meta_path = root.join("session-meta.json");
        let proj = root.join("repo");
        let local_sessions = proj.join(".pi").join("sessions");
        fs::create_dir_all(&local_sessions).unwrap();

        let canon_proj = fs::canonicalize(&proj).unwrap();
        let s1 = local_sessions.join("s1.jsonl");
        let s2 = local_sessions.join("s2.jsonl");
        fs::write(
            &s1,
            format!(
                r#"{{"type":"session","id":"sess-a","name":"Alpha","timestamp":"2026-11-20T10:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();
        fs::write(
            &s2,
            format!(
                r#"{{"type":"session","id":"sess-b","name":"Beta","timestamp":"2026-11-21T12:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        assert!(load_archived_session_ids_from(&meta_path).is_empty());

        let archived = set_session_archived_at(&meta_path, "sess-a", true).unwrap();
        assert!(archived.contains("sess-a"));
        assert!(meta_path.is_file());

        // Reload from disk and verify scanned sessions get tagged properly.
        let reloaded = load_archived_session_ids_from(&meta_path);
        assert!(reloaded.contains("sess-a"));
        assert!(!reloaded.contains("sess-b"));

        let scanned =
            scan_project_sessions_with_root_and_archived("proj-x", &canon_proj, None, &reloaded);
        assert_eq!(scanned.len(), 2);
        let a = scanned.iter().find(|s| s.id == "sess-a").unwrap();
        let b = scanned.iter().find(|s| s.id == "sess-b").unwrap();
        assert_eq!(a.project_id, "proj-x");
        assert!(a.archived);
        assert_eq!(b.project_id, "proj-x");
        assert!(!b.archived);

        // Unarchive persists cleanly.
        let unarchived = set_session_archived_at(&meta_path, "sess-a", false).unwrap();
        assert!(!unarchived.contains("sess-a"));
        assert!(load_archived_session_ids_from(&meta_path).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn safely_deletes_only_jsonl_files_inside_pi_sessions_directories() {
        let root = unique_temp_dir("safe-delete");
        let pi_root = root.join("pi-sessions");
        let proj = root.join("my-app");
        let global_dir = pi_root.join("--my-app--");
        let local_dir = proj.join(".pi").join("sessions");
        fs::create_dir_all(&global_dir).unwrap();
        fs::create_dir_all(&local_dir).unwrap();

        let global_sess = global_dir.join("g1.jsonl");
        let local_sess = local_dir.join("l1.jsonl");
        let outside_jsonl = proj.join("important.jsonl");
        let non_jsonl = local_dir.join("notes.txt");
        fs::write(&global_sess, "{}\n").unwrap();
        fs::write(&local_sess, "{}\n").unwrap();
        fs::write(&outside_jsonl, "{}\n").unwrap();
        fs::write(&non_jsonl, "keep\n").unwrap();

        let empty_registry = ProjectRegistry::default();
        let mut registered = ProjectRegistry::default();
        registered.add_project(&proj).unwrap();

        // Rejects non-jsonl files even inside .pi/sessions/
        assert!(delete_session_file_with_root(
            &non_jsonl.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .is_err());
        assert!(non_jsonl.exists());

        // Rejects .jsonl files outside Pi sessions directories
        assert!(delete_session_file_with_root(
            &outside_jsonl.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .is_err());
        assert!(outside_jsonl.exists());

        // Rejects project-local .pi/sessions/*.jsonl when project is not registered
        assert!(delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&empty_registry),
        )
        .is_err());
        assert!(local_sess.exists());

        // Allows deleting .jsonl inside global Pi sessions root
        assert!(delete_session_file_with_root(
            &global_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());
        assert!(!global_sess.exists());

        // Allows deleting .jsonl inside registered project-local .pi/sessions/
        assert!(delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());
        assert!(!local_sess.exists());

        // Deleting an already-deleted file is idempotent Ok(false)
        assert!(!delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());

        // Symlink inside sessions dir is unlinked directly without deleting its target
        #[cfg(unix)]
        {
            let link_path = local_dir.join("linked.jsonl");
            std::os::unix::fs::symlink(&outside_jsonl, &link_path).unwrap();
            assert!(delete_session_file_with_root(
                &link_path.to_string_lossy(),
                Some(&pi_root),
                Some(&registered),
            )
            .unwrap());
            assert!(fs::symlink_metadata(&link_path).is_err());
            assert!(outside_jsonl.exists(), "symlink target must not be deleted");
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn updated_at_sort_key_orders_just_now_iso8601_and_epoch_chronologically() {
        let mut samples = vec![
            ("epoch-2001", "999999999"),
            ("iso-utc-older", "2024-01-01T00:00:00Z"),
            ("epoch-2023", "1700000000"),
            ("iso-offset-earlier", "2026-01-01T01:00:00+02:00"),
            ("iso-utc-later", "2026-01-01T00:30:00Z"),
            ("just-now", "Just now"),
        ];
        samples.sort_by(|a, b| updated_at_sort_key(b.1).cmp(&updated_at_sort_key(a.1)));
        let ordered: Vec<&str> = samples.into_iter().map(|(label, _)| label).collect();
        assert_eq!(
            ordered,
            vec![
                "just-now",
                "iso-utc-later",
                "iso-offset-earlier",
                "iso-utc-older",
                "epoch-2023",
                "epoch-2001",
            ]
        );
    }
}

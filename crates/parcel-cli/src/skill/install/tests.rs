use super::*;
use std::os::unix::fs::symlink;
use tempfile::tempdir;

fn assert_clean(root: &Path) {
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.unwrap();
        assert!(
            !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".parcel-install-"),
            "{entry:?}"
        );
    }
}

#[test]
fn refresh_updates_only_managed_content() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let install = || install_at(root, false, true, false);
    let first = install().unwrap();
    assert_eq!(first.status, "installed");
    assert_eq!(
        first.target.unwrap(),
        Path::new("../../.agents/skills/parcel")
    );
    let dir = first.dir;
    let doc = dir.join("SKILL.md");
    let original = fs::File::open(&doc).unwrap();
    assert_eq!(install().unwrap().status, "unchanged");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        original.metadata().unwrap().ino(),
        fs::metadata(&doc).unwrap().ino()
    );
    fs::write(&doc, "old release").unwrap();
    fs::remove_file(dir.join("references/cli.md")).unwrap();
    fs::write(
        dir.join(MARKER),
        "managed by parcel skill install (0.0.1)\n",
    )
    .unwrap();
    assert_eq!(install().unwrap().status, "updated");
    assert!(inspect(&dir).unwrap());
    assert_eq!(fs::read_to_string(doc).unwrap(), super::super::skill_md());
    let extra = dir.join("notes");
    fs::write(&extra, "keep").unwrap();
    assert!(install().is_err());
    assert_eq!(fs::read_to_string(extra).unwrap(), "keep");
    assert_clean(root);
}

#[test]
fn either_conflict_blocks_all_writes_and_force_replaces_only_the_leaf() {
    for (conflict, untouched) in [(".agents", ".claude"), (".claude", ".agents")] {
        for kind in ["file", "symlink", "directory"] {
            let temp = tempdir().unwrap();
            let root = temp.path();
            let outside = root.join("foreign");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("SKILL.md"), "safe").unwrap();
            let path = root.join(conflict).join("skills/parcel");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match kind {
                "file" => fs::write(&path, "local").unwrap(),
                "symlink" => symlink(&outside, &path).unwrap(),
                _ => {
                    fs::create_dir(&path).unwrap();
                    fs::write(path.join("SKILL.md"), "legacy").unwrap();
                }
            }
            let err = install_at(root, false, true, false).unwrap_err();
            assert!(err.to_string().contains("--force"));
            assert!(!root.join(untouched).exists());
            let report = install_at(root, false, true, true).unwrap();
            assert_eq!(report.status, "updated");
            assert!(inspect(&report.dir).unwrap());
            assert!(report.link.unwrap().is_symlink());
            assert_eq!(
                fs::read_to_string(outside.join("SKILL.md")).unwrap(),
                "safe"
            );
            assert_clean(root);
        }
    }
}

#[test]
fn force_handles_oversized_files_and_nested_links_without_following_them() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let install = |force| install_at(root, false, false, force);
    let dir = install(false).unwrap().dir;
    fs::File::create(dir.join("SKILL.md"))
        .unwrap()
        .set_len(5 << 20)
        .unwrap();
    assert!(install(false).is_err());
    install(true).unwrap();
    let doc = dir.join("references/cli.md");
    fs::remove_file(&doc).unwrap();
    symlink(root, &doc).unwrap();
    assert!(install(false).is_err());
    assert!(inspect(&install(true).unwrap().dir).unwrap());
    assert_clean(root);
}

#[test]
fn physical_dotfiles_relative_link_and_dangling_recovery() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let dotfiles = root.join("dot/files/claude");
    fs::create_dir_all(&dotfiles).unwrap();
    symlink(&dotfiles, root.join(".claude")).unwrap();
    let install = || install_at(root, false, true, false);
    let report = install().unwrap();
    let link = report.link.unwrap();
    assert!(fs::read_link(&link).unwrap().is_relative());
    assert_eq!(
        link.canonicalize().unwrap(),
        report.dir.canonicalize().unwrap()
    );
    fs::remove_dir_all(&report.dir).unwrap();
    assert_eq!(install().unwrap().status, "updated");
    assert!(link.join("SKILL.md").is_file());
    fs::remove_dir_all(&report.dir).unwrap();
    fs::remove_file(&link).unwrap();
    symlink(&report.dir, &link).unwrap();
    install().unwrap();
    assert!(fs::read_link(&link).unwrap().is_relative());
    assert_clean(root);
}

#[test]
fn aliased_and_nested_slots_are_refused_even_with_force() {
    for (a, b) in [(".agents", ".claude"), (".claude", ".agents")] {
        for suffix in ["", "parcel", "parcel/child"] {
            let temp = tempdir().unwrap();
            let root = temp.path();
            let skills = root.join(a).join("skills");
            let dest = skills.join(suffix);
            fs::create_dir_all(&dest).unwrap();
            fs::write(dest.join("important"), "keep").unwrap();
            fs::create_dir(root.join(b)).unwrap();
            symlink(&dest, root.join(b).join("skills")).unwrap();
            let error = install_at(root, false, true, true).unwrap_err();
            assert!(error.to_string().contains("overlapping"));
            assert!(dest.join("important").is_file());
            assert_clean(root);
        }
    }
}

#[test]
fn project_symlinks_and_non_directory_parents_fail_before_writing() {
    for parent in [".agents", ".agents/skills", ".claude", ".claude/skills"] {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join(parent);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let outside = tempdir().unwrap();
        symlink(outside.path(), &path).unwrap();
        assert!(install_at(&root, true, true, true).is_err());
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "file").unwrap();
        assert!(install_at(&root, false, true, true).is_err());
        assert!(!agents_skill_dir(&root).exists());
        assert_clean(&root);
    }
}

#[test]
fn plugin_advice_only_for_the_user_cli_plugin() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let settings = root.join("settings");
    fs::create_dir(root.join(".claude")).unwrap();
    symlink(&settings, root.join(".claude/settings.json")).unwrap();
    let write = |plugin: &str| {
        fs::write(
            &settings,
            serde_json::json!({"enabledPlugins": {plugin: true}}).to_string(),
        )
        .unwrap()
    };
    write("parcel-mcp@parcel");
    assert!(install_at(root, false, true, false).unwrap().note.is_none());
    write("parcel@parcel");
    assert!(install_at(root, false, true, false)
        .unwrap()
        .note
        .unwrap()
        .contains("--no-claude"));
    assert!(install_at(root, false, false, false)
        .unwrap()
        .note
        .is_none());
}

#[test]
fn verification_failure_restores_both_slots_and_reports_failed_restore() {
    for replace_link in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = agents_skill_dir(&root);
        let link = root.join(".claude/skills/parcel");
        for path in [&dir, &link] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "original").unwrap();
        }
        let changes = vec![
            Change::skill(&dir, metadata(&dir).unwrap()),
            Change::link(&link, metadata(&link).unwrap(), &dir),
        ];
        let err = transaction::commit(changes, true, || {
            assert!(link.join("SKILL.md").is_file());
            if replace_link {
                fs::rename(&link, root.join("moved")).unwrap();
                fs::write(&link, "concurrent").unwrap();
            }
            anyhow::bail!("injected failure")
        })
        .unwrap_err();
        assert_eq!(fs::read_to_string(&dir).unwrap(), "original");
        if replace_link {
            assert_eq!(fs::read_to_string(&link).unwrap(), "concurrent");
            let text = err.to_string();
            assert!(text.contains("rollback failed"));
            let backup = Path::new(text.split_once("Recovery directory: ").unwrap().1).join("old");
            assert_eq!(fs::read_to_string(backup).unwrap(), "original");
        } else {
            assert_eq!(fs::read_to_string(&link).unwrap(), "original");
            assert_clean(&root);
        }
    }
}

#[test]
fn named_pipes_in_settings_or_foreign_targets_do_not_block() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let link = install_at(root, false, true, false).unwrap().link.unwrap();
    let pipe = root.join(".claude/settings.json");
    // The program, since rustix has no call for it on macOS.
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    fs::remove_file(&link).unwrap();
    symlink(&pipe, &link).unwrap();
    assert!(install_at(root, false, true, false).is_err());
    let report = install_at(root, false, true, true).unwrap();
    assert!(report.note.is_none());
    assert!(pipe.exists());
}

#[test]
fn parent_rename_cannot_redirect_the_swap_or_rollback() {
    use super::directory::Directory;
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let skills = root.join("skills");
    let parent = Directory::open(&skills, true).unwrap();
    let work = Directory::open(&root.join("stage"), true).unwrap();
    let moved = root.join("moved");
    fs::write(skills.join("parcel"), "ours").unwrap();
    let original = fs::metadata(skills.join("parcel")).unwrap();
    parent.check("parcel", &original).unwrap();
    fs::rename(&skills, &moved).unwrap();
    fs::create_dir(&skills).unwrap();
    fs::write(skills.join("parcel"), "foreign").unwrap();
    parent.move_to("parcel", &work, "old").unwrap();
    work.check("old", &original).unwrap();
    assert!(parent.verify().is_err());
    work.move_to("old", &parent, "parcel").unwrap();
    assert_eq!(fs::read(moved.join("parcel")).unwrap(), b"ours");
    assert_eq!(fs::read(skills.join("parcel")).unwrap(), b"foreign");
}

#[test]
fn concurrent_additions_survive_refresh_and_rollback() {
    for add_to_backup in [true, false] {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = install_at(&root, false, false, false).unwrap().dir;
        fs::write(dir.join("SKILL.md"), "before").unwrap();
        let changes = vec![Change::skill(&dir, metadata(&dir).unwrap())];
        let error = transaction::commit(changes, false, || {
            if add_to_backup {
                let stage = fs::read_dir(root.join(".agents"))?
                    .find_map(|e| {
                        let path = e.ok()?.path().join("old");
                        path.is_dir().then_some(path)
                    })
                    .unwrap();
                fs::write(stage.join("notes"), "keep")?;
                Ok(())
            } else {
                fs::write(dir.join("notes"), "keep")?;
                anyhow::bail!("injected verification failure")
            }
        })
        .unwrap_err();
        assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), b"before");
        if add_to_backup {
            assert_eq!(fs::read(dir.join("notes")).unwrap(), b"keep");
            assert_clean(&root);
        } else {
            let msg = error.to_string();
            let saved = Path::new(msg.split_once("Recovery directory: ").unwrap().1);
            assert_eq!(fs::read(saved.join("new/notes")).unwrap(), b"keep");
        }
    }
}

#[test]
fn stage_outside_skills_unless_the_scan_root_is_a_mount() {
    use super::directory::Directory;
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let ordinary = Directory::open(&root.join("skills"), true).unwrap();
    assert_eq!(ordinary.staging_parent().unwrap(), root);
    #[cfg(target_os = "linux")]
    {
        // A read-only check: no shared-memory files are created.
        let mount = Path::new("/dev/shm");
        if mount.is_dir() && mount.canonicalize().unwrap() == mount {
            use std::os::unix::fs::MetadataExt;
            let dir = Directory::open(mount, false).unwrap();
            assert_eq!(
                fs::metadata(dir.staging_parent().unwrap()).unwrap().dev(),
                fs::metadata(mount).unwrap().dev()
            );
        }
    }
}

#[test]
fn last_minute_files_are_never_recursively_removed() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = install_at(&root, false, false, false).unwrap().dir;
    let parent = directory::Directory::open(dir.parent().unwrap(), false).unwrap();
    fs::write(dir.join("references/notes"), "keep").unwrap();
    assert!(parent.remove_managed("parcel").is_err());
    assert_eq!(fs::read(dir.join("references/notes")).unwrap(), b"keep");

    // A removal: files of another version, and one that came after the check.
    fs::remove_dir_all(&dir).unwrap();
    install_at(&root, false, false, false).unwrap();
    fs::write(dir.join("references/.DS_Store"), "").unwrap();
    fs::create_dir(dir.join("empty")).unwrap();
    let check = || status::check_removable(&dir, &metadata(&dir).unwrap().unwrap(), &dir, false);
    let checked = check().unwrap();
    fs::write(dir.join("references/notes"), "keep").unwrap();
    assert!(parent.remove_listed("parcel", &checked).is_err());
    assert_eq!(fs::read(dir.join("references/notes")).unwrap(), b"keep");
    assert!(check().is_err());
    fs::remove_dir_all(&dir).unwrap();
    install_at(&root, false, false, false).unwrap();
    fs::write(dir.join("references/.DS_Store"), "").unwrap();
    fs::create_dir(dir.join("empty")).unwrap();
    parent.remove_listed("parcel", &checked).unwrap();
    assert!(dir.symlink_metadata().is_err());
}

/// The vector in the shared convention, so every CLI computes the same one.
#[test]
fn fingerprint_matches_the_shared_vector() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("references")).unwrap();
    fs::write(root.join("SKILL.md"), "hello\n").unwrap();
    fs::write(root.join("references/a.md"), "world\n").unwrap();
    fs::write(root.join("references/.DS_Store"), "").unwrap();
    fs::write(root.join(MARKER), "ignored").unwrap();
    assert_eq!(
        status::read_tree(root).unwrap().unwrap().fingerprint,
        "fbd45a481ea0fd73ae4a10f6ad7ecec299c21f96c1cd2a0f27bdb5cf9bfaa297"
    );
    symlink("SKILL.md", root.join("link")).unwrap();
    assert!(status::read_tree(root).unwrap().is_none());
}

#[test]
fn a_failed_removal_puts_both_back() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let report = install_at(&root, false, true, false).unwrap();
    let (dir, link) = (report.dir, report.link.unwrap());
    let changes = || {
        [&dir, &link]
            .map(|path| Change::remove(path, &metadata(path).unwrap().unwrap()))
            .into()
    };
    let gone = || dir.symlink_metadata().is_err() && link.symlink_metadata().is_err();
    let error = transaction::commit(changes(), false, || {
        assert!(gone());
        anyhow::bail!("injected failure")
    });
    assert!(format!("{:#}", error.unwrap_err()).contains("injected failure"));
    assert!(inspect(&dir).unwrap() && same_directory(&link, &dir).unwrap());
    assert_clean(&root);

    // Edited between the first look and the swap.
    let error = transaction::commit(changes(), false, || {
        let moved = fs::read_dir(root.join(".agents"))?
            .find_map(|entry| {
                let path = entry.ok()?.path().join("old");
                path.is_dir().then_some(path)
            })
            .unwrap();
        Ok(fs::write(moved.join("SKILL.md"), "mine")?)
    });
    assert!(format!("{:#}", error.unwrap_err()).contains("was edited"));
    assert_eq!(fs::read_to_string(link.join("SKILL.md")).unwrap(), "mine");
    assert_clean(&root);

    transaction::commit(changes(), true, || Ok(())).unwrap();
    assert!(gone());
    assert_clean(&root);
}

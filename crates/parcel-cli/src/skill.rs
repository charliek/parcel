//! The bundled agent skill (`skills/parcel/` in the repo), embedded at build
//! time so `parcel skill install` works from a release binary.

#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};

mod install;
pub use install::install;
pub use install::status::{status, uninstall};

/// One file of the skill, relative to the skill directory.
pub struct SkillFile {
    pub path: &'static str,
    pub contents: &'static str,
}

/// Every file of the skill. `tests::embeds_every_repo_file` fails if a file is
/// added to `skills/parcel/` without being listed here.
pub const SKILL_FILES: &[SkillFile] = &[
    SkillFile {
        path: "SKILL.md",
        contents: include_str!("../../../skills/parcel/SKILL.md"),
    },
    SkillFile {
        path: "references/authoring.md",
        contents: include_str!("../../../skills/parcel/references/authoring.md"),
    },
    SkillFile {
        path: "references/cli.md",
        contents: include_str!("../../../skills/parcel/references/cli.md"),
    },
    SkillFile {
        path: "references/troubleshooting.md",
        contents: include_str!("../../../skills/parcel/references/troubleshooting.md"),
    },
];

pub fn skill_md() -> &'static str {
    SKILL_FILES[0].contents
}

pub fn home_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("set HOME or pass --project or --dir")?;
    let home = PathBuf::from(home);
    ensure!(home.is_absolute(), "HOME must be an absolute path");
    Ok(home)
}

pub fn agents_skill_dir(root: &Path) -> PathBuf {
    root.join(".agents/skills/parcel")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How search matches, in the words every skill, PLAN.md and the
    /// CHANGELOG use (plan 002 §3.4).
    const RELAXED_RULE: &str = "every word must match; when nothing does, parcels matching \
        any of the words are returned, best first, and marked relaxed; operators (quotes, \
        `-word`, `or`) turn that off";

    fn repo_skill_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/parcel")
    }

    fn repo_file(path: &str) -> String {
        let full = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(path);
        fs::read_to_string(&full).unwrap_or_else(|e| panic!("{}: {e}", full.display()))
    }

    /// The MCP plugin ships its own copy of the authoring guide (an installed
    /// plugin can't reach files outside its directory); it must stay the CLI
    /// skill's.
    #[test]
    fn the_mcp_plugin_carries_the_same_authoring_guide() {
        assert_eq!(
            repo_file("plugins/parcel-mcp/skills/parcel-mcp/references/authoring.md"),
            repo_file("skills/parcel/references/authoring.md"),
            "copy skills/parcel/references/authoring.md over the parcel-mcp plugin's"
        );
    }

    /// Both plugins release with the CLI, at its version (update-version.sh).
    #[test]
    fn both_plugin_manifests_carry_the_workspace_version() {
        for manifest in [
            ".claude-plugin/plugin.json",
            "plugins/parcel-mcp/.claude-plugin/plugin.json",
        ] {
            let json: serde_json::Value = serde_json::from_str(&repo_file(manifest)).unwrap();
            assert_eq!(
                json["version"],
                env!("CARGO_PKG_VERSION"),
                "{manifest}: run scripts/release/update-version.sh"
            );
        }
    }

    #[test]
    fn embedded_bytes_match_the_repo_files() {
        for file in SKILL_FILES {
            let on_disk = fs::read_to_string(repo_skill_dir().join(file.path)).unwrap();
            assert_eq!(file.contents, on_disk, "{} is stale", file.path);
        }
    }

    #[test]
    fn embeds_every_repo_file() {
        let root = repo_skill_dir();
        let mut on_disk: Vec<String> = walkdir::WalkDir::new(&root)
            .into_iter()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                e.path()
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        on_disk.sort();
        let mut embedded: Vec<String> = SKILL_FILES.iter().map(|f| f.path.to_string()).collect();
        embedded.sort();
        assert_eq!(embedded, on_disk);
    }

    #[test]
    fn skill_has_frontmatter() {
        let md = skill_md();
        assert!(
            md.starts_with("---\nname: parcel\ndescription: ")
                && md
                    .split_once("\n---\n")
                    .is_some_and(|(_, body)| !body.trim().is_empty())
        );
    }

    #[test]
    fn skill_teaches_the_feedback_loop_and_page_data() {
        let md = skill_md();
        for needle in [
            "parcel comments list",
            "parcel comments resolve",
            "--reply",
            "--parcel <ref>",
            "window.parcel.data",
            "canWrite",
            "parcel data set",
        ] {
            assert!(
                md.contains(needle),
                "SKILL.md no longer mentions {needle:?}"
            );
        }
        // Every reference SKILL.md links to is bundled.
        for link in md.split("](").skip(1) {
            let target = &link[..link.find(')').unwrap()];
            if target.starts_with("references/") {
                assert!(
                    SKILL_FILES.iter().any(|f| f.path == target),
                    "SKILL.md links to {target}, which is not bundled"
                );
            }
        }
    }

    #[test]
    fn skill_teaches_visibility_and_sharing() {
        let md = skill_md();
        for needle in [
            "--internal",
            "parcel share <ref>",
            "--role commenter",
            "parcel shares <ref>",
            "parcel unshare <ref>",
            "parcel list --shared",
            "public links are turned off",
            "no lasting credential",
        ] {
            assert!(
                md.contains(needle),
                "SKILL.md no longer mentions {needle:?}"
            );
        }
    }

    #[test]
    fn skill_teaches_tags_and_slugs() {
        let md = skill_md();
        for needle in [
            "Organize and find parcels",
            "parcel tags",
            "project:",
            "kind:",
            "--kind",
            "--tag",
            "--slug",
            "parcel link",
            "--markdown",
            "--page",
            "parcel archive",
            "@<handle>/",
            RELAXED_RULE,
            "No exact matches; showing parcels that match any of the words.",
            "two or three distinctive words",
            "as its git remote spells it",
        ] {
            assert!(
                md.contains(needle),
                "SKILL.md no longer mentions {needle:?}"
            );
        }
        // The canonical kinds are the server's and the MCP server's instructions' too.
        for kind in [
            "plan",
            "discovery",
            "research",
            "report",
            "review",
            "dashboard",
            "prototype",
            "notes",
        ] {
            assert!(md.contains(kind), "SKILL.md lost the kind {kind:?}");
        }
        // The reference documents what the skill points at.
        let cli = SKILL_FILES
            .iter()
            .find(|f| f.path == "references/cli.md")
            .expect("cli.md is bundled")
            .contents;
        for needle in [
            "parcel tags rename",
            "parcel tag <ref>",
            "parcel archive <ref>",
            "parcel link <ref>",
            "parcel handle",
            "--set-tags",
            "canonical_url",
            "ParcelListItem",
            "the legacy `/shared` endpoint",
            "this server doesn't support",
        ] {
            assert!(
                cli.contains(needle),
                "references/cli.md no longer mentions {needle:?}"
            );
        }
    }

    #[test]
    fn the_mcp_skill_teaches_tags_and_slugs() {
        let md = repo_file("plugins/parcel-mcp/skills/parcel-mcp/SKILL.md");
        for needle in [
            "list_tags",
            "rename_tag",
            "delete_tag",
            "list_parcels",
            "which",
            "add_tags",
            "slug:",
            "canonical_url",
            "pages",
            "@handle/slug",
            "project:",
            "kind:",
            RELAXED_RULE,
            "relaxed: true",
            "two or three distinctive words",
        ] {
            assert!(
                md.contains(needle),
                "the parcel-mcp SKILL.md no longer mentions {needle:?}"
            );
        }
    }

    #[test]
    fn skill_descriptions_fit_loaders() {
        // Agent skill loaders cap the description at 1024 characters; the MCP
        // plugin's skill is held to it too.
        let mcp = repo_file("plugins/parcel-mcp/skills/parcel-mcp/SKILL.md");
        for md in [skill_md(), mcp.as_str()] {
            let line = md
                .lines()
                .find(|l| l.starts_with("description: "))
                .expect("a description line");
            let description = line.trim_start_matches("description: ").trim_matches('"');
            let chars = description.chars().count();
            assert!(
                (1..=1024).contains(&chars),
                "description is {chars} characters"
            );
        }
    }
}

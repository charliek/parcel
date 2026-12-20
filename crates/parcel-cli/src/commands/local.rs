//! Commands that only touch local files: `skill …` and `config …`.

use anyhow::Result;

use crate::cli::{ConfigCommand, SkillCommand, SkillInstallArgs};
use crate::config::{self, ServerSource, Settings, TokenSource};
use crate::output;
use crate::skill;

pub fn skill(command: Option<SkillCommand>) -> Result<()> {
    let Some(command) = command else {
        use clap::CommandFactory;
        let mut cli = crate::cli::Cli::command();
        cli.build();
        let help = cli.find_subcommand_mut("skill").unwrap().render_help();
        return output::print(&format!("{help}\n"));
    };
    match command {
        SkillCommand::Install(args) => skill_install(args),
        SkillCommand::Show => output::print(skill::skill_md()),
        SkillCommand::Path => {
            let path = skill::agents_skill_dir(&skill::home_dir()?).join("SKILL.md");
            output::print(&format!("{}\n", path.display()))
        }
    }
}

fn skill_install(args: SkillInstallArgs) -> Result<()> {
    let json = args.json;
    let result = skill::install(args)?;
    if json {
        return output::print(&format!("{}\n", serde_json::to_string(&result)?));
    }
    let mut out = format!(
        "{} parcel skill ({}) at {}\n",
        result.status,
        result.scope,
        result.dir.display()
    );
    if let (Some(link), Some(target)) = (result.link, result.target) {
        out.push_str(&format!("  {} -> {}\n", link.display(), target.display()));
    }
    if let Some(note) = result.note {
        eprintln!("note: {note}");
    }
    output::print(&output::printable(&out))
}

pub fn config(mut settings: Settings, command: ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Show => {
            let server_from = match settings.server_source {
                ServerSource::Flag => "from --server / PARCEL_SERVER",
                ServerSource::Profile => "from the profile",
                ServerSource::Default => "default",
            };
            let token = match settings.token_source {
                TokenSource::Env => "set (from PARCEL_TOKEN)".to_string(),
                TokenSource::Profile => "set (saved in the profile)".to_string(),
                TokenSource::None => match &settings.token_server_mismatch {
                    Some(other) => {
                        format!("not set for this server (profile is logged in to {other})")
                    }
                    None => "not set (run `parcel login`)".to_string(),
                },
            };
            let mut profiles: Vec<&str> = settings
                .config
                .profiles
                .keys()
                .map(String::as_str)
                .collect();
            if !profiles.contains(&settings.profile.as_str()) {
                profiles.push(&settings.profile);
            }
            profiles.sort_unstable();
            output::print(&format!(
                "profile:  {}\nserver:   {} ({server_from})\ntoken:    {token}\nconfig:   {}\nprofiles: {}\n",
                settings.profile,
                settings.server_display(),
                settings.store.path().display(),
                profiles.join(", ")
            ))
        }
        ConfigCommand::SetServer { url } => {
            let server = config::parse_server(&url)?;
            let display = config::server_string(&server);
            let mut profile = settings.profile_entry();
            let previous = profile
                .server
                .clone()
                .unwrap_or_else(|| config::DEFAULT_SERVER.to_string());
            let mut note = String::new();
            // A token only works on the server that issued it.
            if profile.token.is_some() && previous != display {
                profile.token = None;
                note = format!(
                    "Removed the saved token for {previous}; run `parcel login` to sign in to {display}.\n"
                );
            }
            profile.server = Some(display.clone());
            settings.save_profile(profile)?;
            output::print(&format!(
                "Profile {:?} now uses {display}\n{note}",
                settings.profile
            ))
        }
    }
}

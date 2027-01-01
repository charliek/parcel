//! Commands that only touch local files: `skill …` and `config …`.

use anyhow::Result;

use crate::cli::{ConfigCommand, SkillCommand, SkillInstallArgs};
use crate::config::{self, ServerSource, Settings};
use crate::output;
use crate::sign_in::SignIn;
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
        SkillCommand::Status(args) => report(&skill::status(args.project)?, args.json),
        SkillCommand::Uninstall(args) => {
            report(&skill::uninstall(args.project, args.force)?, args.json)
        }
        SkillCommand::Show => output::print(skill::skill_md()),
        SkillCommand::Path => {
            let path = skill::agents_skill_dir(&skill::home_dir()?).join("SKILL.md");
            output::print(&format!("{}\n", path.display()))
        }
    }
}

fn report<T: serde::Serialize + std::fmt::Display>(result: &T, json: bool) -> Result<()> {
    if json {
        return output::print(&format!("{}\n", serde_json::to_string(result)?));
    }
    output::print(&output::printable(&result.to_string()))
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
            let mut login = login_state(&settings)?;
            if settings.env_token.is_some() {
                login = format!("PARCEL_TOKEN, sent as it is (without it: {login})");
            }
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
                "profile:  {}\nserver:   {} ({server_from})\nlogin:    {login}\nconfig:   {}\nprofiles: {}\n",
                settings.profile,
                settings.server_display(),
                settings.store.path().display(),
                profiles.join(", ")
            ))
        }
        ConfigCommand::SetServer { url } => {
            let server = config::parse_server(&url)?;
            let display = config::server_string(&server);
            let mut note = String::new();
            settings.update_profile(|profile| {
                // An older parcel's token only works on the server that issued it.
                let previous = profile.server.take();
                let previous =
                    config::parse_server(previous.as_deref().unwrap_or(config::DEFAULT_SERVER));
                let previous = previous.ok();
                if previous.as_ref() != Some(&server) && profile.token.take().is_some() {
                    let from =
                        previous.map_or("another server".into(), |p| config::server_string(&p));
                    note = format!("Removed the API token an older parcel saved for {from}.\n");
                }
                profile.server = Some(display.clone());
            })?;
            settings.server = server;
            // Logins are kept per server: the one at the previous server stays.
            if !settings.has_login() {
                note.push_str(&format!(
                    "Run `{}` to sign in to {display}.\n",
                    settings.login_command_here()
                ));
            }
            output::print(&format!(
                "Profile {:?} now uses {display}\n{note}",
                settings.profile
            ))
        }
    }
}

/// Whose login this profile has at this server, and from where. Never a token.
fn login_state(settings: &Settings) -> Result<String> {
    if settings.has_login() {
        return Ok(match SignIn::of(settings)?.details() {
            Ok(Some(login)) => {
                let account = &login.account;
                let who = account.email.as_ref().unwrap_or(&account.subject);
                format!("{who}, signed in at {}", login.config.issuer())
            }
            Ok(None) => format!("none (run `{}`)", settings.login_command()),
            Err(why) => format!("unusable: {}", output::printable(&format!("{why:#}"))),
        });
    }
    let why = if settings.has_old_token() {
        "; the API token an older parcel saved is no longer used".into()
    } else if let Some(other) = settings.logged_in_elsewhere() {
        format!("; this profile is logged in to {other}")
    } else {
        String::new()
    };
    Ok(format!("none (run `{}`{why})", settings.login_command()))
}

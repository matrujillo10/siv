//! Inventory the installed CLI directly from the parser. No project, config,
//! solver or executable discovery is needed to ask which commands exist.
use super::{Cli, OutputFormat, report::json::BUILD};
use clap::{Arg, Command, CommandFactory};
use serde::Serialize;

#[derive(Serialize)]
struct Entry {
    path: String,
    usage: String,
    about: String,
    arguments: Vec<Argument>,
}

#[derive(Serialize)]
struct Argument {
    position: Option<usize>,
    syntax: String,
    long: Option<String>,
    short: Option<char>,
    global: bool,
    required: bool,
    help: String,
    defaults: Vec<String>,
    choices: Vec<String>,
}

fn argument(arg: &Arg) -> Argument {
    let defaults = if arg.get_action().takes_values() && !arg.is_hide_default_value_set() {
        arg.get_default_values()
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect()
    } else {
        Vec::new()
    };
    let choices = if arg.is_hide_possible_values_set() {
        Vec::new()
    } else {
        arg.get_possible_values()
            .into_iter()
            .filter(|v| !v.is_hide_set())
            .map(|v| v.get_name().to_owned())
            .collect()
    };
    Argument {
        position: arg.get_index(),
        syntax: arg.to_string(),
        long: arg.get_long().map(|flag| format!("--{flag}")),
        short: arg.get_short(),
        global: arg.is_global_set(),
        required: arg.is_required_set(),
        help: arg
            .get_long_help()
            .or_else(|| arg.get_help())
            .map(ToString::to_string)
            .unwrap_or_default(),
        defaults,
        choices,
    }
}

fn collect(cmd: &mut Command, entries: &mut Vec<Entry>) {
    let root = entries.is_empty();
    entries.push(Entry {
        path: cmd.get_bin_name().unwrap_or(cmd.get_name()).to_owned(),
        usage: cmd
            .render_usage()
            .to_string()
            .trim_start_matches("Usage: ")
            .to_owned(),
        about: cmd.get_about().map(ToString::to_string).unwrap_or_default(),
        arguments: cmd
            .get_arguments()
            .filter(|a| !a.is_hide_set() && !a.is_hide_long_help_set())
            // Inherited options and built-in help appear once at the root.
            .filter(|a| root || !(a.is_global_set() || a.get_long() == Some("help")))
            .map(argument)
            .collect(),
    });
    for child in cmd.get_subcommands_mut() {
        if !child.is_hide_set() && child.get_name() != "help" {
            collect(child, entries);
        }
    }
}

pub fn print(format: OutputFormat) {
    let mut cli = Cli::command();
    cli.build();
    let mut commands = Vec::new();
    collect(&mut cli, &mut commands);
    match format {
        OutputFormat::Json => {
            let inventory = serde_json::json!({
                "schema_version": 1,
                "build": BUILD,
                "commands": commands,
            });
            println!("{}", serde_json::to_string_pretty(&inventory).unwrap());
        }
        OutputFormat::Human => {
            println!(
                "siv {} command reference",
                cli.get_long_version().unwrap_or_default()
            );
            for entry in commands {
                println!("\n{}\n  {}", entry.usage, entry.about);
                for arg in entry.arguments {
                    println!("  {:<26} {}", arg.syntax, arg.help);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_do_not_depend_on_the_internal_field_name() {
        let inventory = |first, second| {
            let mut cmd = Command::new("tool")
                .arg(Arg::new(first).value_name("SOURCE"))
                .arg(Arg::new(second).value_name("DEST"));
            cmd.build();
            let mut entries = Vec::new();
            collect(&mut cmd, &mut entries);
            serde_json::to_value(&entries[0].arguments).unwrap()
        };
        let original = inventory("src", "dst");
        assert_eq!(original, inventory("input", "output"));
        assert_eq!(original[0]["position"], 1);
        assert_eq!(original[1]["position"], 2);
    }

    #[test]
    fn hidden_commands_flags_and_choices_stay_out_of_the_inventory() {
        let mut cli = Command::new("tool")
            .subcommand(Command::new("internal").hide(true))
            .arg(Arg::new("private").long("private").hide(true))
            .arg(Arg::new("mode").long("mode").value_parser([
                clap::builder::PossibleValue::new("public"),
                clap::builder::PossibleValue::new("private").hide(true),
            ]));
        cli.build();
        let mut entries = Vec::new();
        collect(&mut cli, &mut entries);
        assert_eq!(entries.len(), 1);
        let flags = &entries[0].arguments;
        assert!(flags.iter().all(|a| a.long.as_deref() != Some("--private")));
        assert_eq!(
            flags
                .iter()
                .find(|a| a.long.as_deref() == Some("--mode"))
                .unwrap()
                .choices,
            ["public"]
        );
    }
}

// ABOUTME: Parser for command markdown files with YAML frontmatter
// ABOUTME: Extracts command definitions from .md files following the agent parser pattern
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use dravr_canot::commands::{CommandDefinition, CommandRole};
use serde::Deserialize;
use tracing::{debug, info, warn};

/// YAML frontmatter parsed from command markdown file
#[derive(Debug, Clone, Deserialize)]
struct CommandFrontmatter {
    /// Unique command identifier (e.g., "group-status")
    name: String,
    /// The command string (e.g., "/group status")
    command: String,
    /// Alternative command strings
    #[serde(default)]
    aliases: Vec<String>,
    /// One-line description for help and Telegram bot menu
    description: String,
    /// Domain grouping (e.g., "general", "group", "coach")
    domain: String,
    /// Argument signature shown after the command in `/help` — literal
    /// alternatives as `yes|no`, optional groups as `[week|today]`,
    /// free values as lowercase placeholders like `area/city`.
    ///
    /// Absent for commands that take no arguments. Angle brackets are
    /// deliberately not part of the convention: `/help` renders as plain
    /// text, and Slack turns `<...>` into a link.
    #[serde(default)]
    arguments: Option<String>,
    /// This command acts on the caller alone, not on the room it is typed in.
    ///
    /// An account setting, a guided interview, a personal plan: the answer
    /// concerns one athlete and is delivered privately even when the command
    /// arrives in a shared room. Every command stays offered everywhere — a
    /// menu that hides rows costs discoverability and lies by omission, since
    /// the command still runs when typed — so this only changes how the entry
    /// is *described* in a group's menu.
    ///
    /// This is about what the command ACTS ON, not how its reply is
    /// delivered. Delivery is already private for nearly everything —
    /// `ROOM_VISIBLE_COMMANDS` is a handful of entries — so "answers you
    /// privately" would mark almost the whole catalogue and tell a reader
    /// nothing. `/group status` reports the room and is not personal;
    /// `/group consent` toggles one athlete's own sharing and is; `/plan
    /// share` posts the caller's own plan to the room and is not.
    #[serde(default)]
    personal: bool,
}

/// A loaded command catalog: the command definitions plus the argument
/// signatures `/help` renders beside them.
///
/// `CommandDefinition` is canonical in dravr-canot and carries no argument
/// field, so the signatures travel next to it in a name-keyed index built
/// from the very same markdown files — one catalog, one parse.
#[derive(Debug)]
pub struct CommandCatalog {
    /// Every command definition parsed from the catalog directory.
    pub definitions: Vec<CommandDefinition>,
    /// Command name → argument signature, for commands that take arguments.
    pub arg_specs: HashMap<String, String>,
    /// Names of the commands that act on their caller alone, which a shared
    /// room's menu marks. Travels beside the definitions for the same reason
    /// `arg_specs` does: the field is this catalog's, not dravr-canot's
    /// schema.
    pub personal: HashSet<String>,
}

/// Whether a command whose argument signature is `signature` needs a value
/// typed after it.
///
/// The signature convention puts every optional part in square brackets
/// (`[week|today]`), so a signature with anything left outside them names a
/// value the command cannot run without (`area/city`, `fr|en|es|de|pt`,
/// `[coach] yes|no`). A menu row is a bare command with nothing after it, so
/// such a command is the one a tap cannot run. A bracket left open or closed
/// without an opening one is read as required: a malformed signature never
/// passes for optional.
#[must_use]
pub fn requires_argument(signature: &str) -> bool {
    let mut depth = 0_i32;
    let mut outside = false;
    for c in signature.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            c if depth == 0 && !c.is_whitespace() => outside = true,
            _ => {}
        }
        if depth < 0 {
            return true;
        }
    }
    outside || depth != 0
}

/// One command as parsed from its markdown file: the canonical definition plus
/// the argument signature [`CommandDefinition`] has no field for.
struct ParsedCommand {
    /// The definition as dravr-canot models it.
    definition: CommandDefinition,
    /// Argument signature, absent for commands taking no arguments.
    arguments: Option<String>,
    /// Whether this command acts on its caller alone.
    personal: bool,
}

/// Parse a single command markdown file into a [`ParsedCommand`].
fn parse_command_file(content: &str) -> Option<ParsedCommand> {
    // Split frontmatter from body
    let content = content.trim();
    if !content.starts_with("---") {
        return None;
    }

    let after_first = &content[3..];
    let end_idx = after_first.find("---")?;
    let frontmatter_str = &after_first[..end_idx];

    let fm: CommandFrontmatter = serde_saphyr::from_str(frontmatter_str).ok()?;

    let arguments = fm
        .arguments
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty());

    Some(ParsedCommand {
        definition: CommandDefinition {
            name: fm.name,
            command: fm.command,
            aliases: fm.aliases,
            description: fm.description,
            domain: fm.domain,
            // Who a command admits is decided by its handler's
            // `CommandHandler::is_available`, next to the check `execute`
            // enforces. These two fields are dravr-canot's schema and no code
            // in either crate reads them, so the catalog no longer declares
            // them and they carry the "nothing declared" values.
            required_role: CommandRole::Any,
            requires_group: false,
        },
        arguments,
        personal: fm.personal,
    })
}

/// Load the whole command catalog from a directory tree.
///
/// Recursively scans for `.md` files, parses YAML frontmatter, and returns
/// the [`CommandDefinition`]s together with the argument signatures `/help`
/// renders next to them.
///
/// Skips files that fail to parse (logged at WARN level).
#[must_use]
pub fn load_command_catalog(commands_dir: &Path) -> CommandCatalog {
    let mut catalog = CommandCatalog {
        definitions: Vec::new(),
        arg_specs: HashMap::new(),
        personal: HashSet::new(),
    };

    if !commands_dir.exists() {
        warn!(
            path = %commands_dir.display(),
            "Commands directory not found, starting with empty command registry"
        );
        return catalog;
    }

    load_recursive(commands_dir, &mut catalog);

    info!(
        count = catalog.definitions.len(),
        with_arguments = catalog.arg_specs.len(),
        personal = catalog.personal.len(),
        "Loaded command definitions from {}",
        commands_dir.display()
    );

    catalog
}

// Cognitive complexity split: recursive loader delegates file processing
fn load_recursive(dir: &Path, catalog: &mut CommandCatalog) {
    let Ok(entries) = fs::read_dir(dir) else {
        warn!(path = %dir.display(), "Failed to read commands directory");
        return;
    };

    for entry in entries.flatten() {
        process_entry(&entry.path(), catalog);
    }
}

fn process_entry(path: &Path, catalog: &mut CommandCatalog) {
    if path.is_dir() {
        load_recursive(path, catalog);
        return;
    }

    if path.extension().is_none_or(|ext| ext != "md") {
        return;
    }

    match fs::read_to_string(path) {
        Ok(content) => add_to_catalog(path, &content, catalog),
        Err(e) => {
            warn!(path = %path.display(), error = %e, "Failed to read command file");
        }
    }
}

// Cognitive complexity split: file processing delegates catalog insertion
fn add_to_catalog(path: &Path, content: &str, catalog: &mut CommandCatalog) {
    let Some(parsed) = parse_command_file(content) else {
        warn!(path = %path.display(), "Failed to parse command file");
        return;
    };
    let def = parsed.definition;

    debug!(name = %def.name, command = %def.command, "Loaded command");
    if let Some(args) = parsed.arguments {
        catalog.arg_specs.insert(def.name.clone(), args);
    }
    if parsed.personal {
        catalog.personal.insert(def.name.clone());
    }
    catalog.definitions.push(def);
}

#[cfg(test)]
mod tests {
    use super::requires_argument;

    #[test]
    fn a_signature_with_a_part_outside_brackets_requires_an_argument() {
        for signature in [
            "area/city",
            "fr|en|es|de|pt",
            "action-id",
            "[coach] yes|no",
            "[week|today",
            "]week",
        ] {
            assert!(
                requires_argument(signature),
                "bug: `{signature}` names a value the command cannot run without"
            );
        }
    }

    #[test]
    fn a_signature_made_only_of_optional_groups_requires_none() {
        for signature in [
            "[week|today]",
            "[athlete] [week|today]",
            "[query|category]",
            "",
        ] {
            assert!(
                !requires_argument(signature),
                "bug: `{signature}` is optional throughout, so the bare command runs"
            );
        }
    }
}

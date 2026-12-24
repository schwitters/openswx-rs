//! Command-line interface for reading, dumping, and editing SolidWorks documents.

#![forbid(unsafe_code)]

mod commands;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use crate::commands::{
    PropertyTypeArg, run_bom, run_configs_list, run_cutlist_list, run_cutlist_remove,
    run_cutlist_set, run_dump, run_props_list, run_props_remove, run_props_set, run_refs_list,
    run_refs_replace, run_thirdparty_get, run_thirdparty_list, run_thirdparty_remove,
    run_thirdparty_set,
};

#[derive(Debug, Parser)]
#[command(
    name = "openswx",
    version,
    about = "Read, dump, and edit SolidWorks document metadata, custom properties, and references."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Dump full document metadata as JSON.
    Dump {
        /// Path to the SolidWorks file (.SLDPRT, .SLDASM, or .SLDDRW).
        file: PathBuf,
        /// Emit compact single-line JSON instead of pretty-printed JSON.
        #[arg(long)]
        compact: bool,
    },
    /// Read or modify custom properties.
    Props {
        #[command(subcommand)]
        action: PropsAction,
    },
    /// Inspect or replace external document references.
    Refs {
        #[command(subcommand)]
        action: RefsAction,
    },
    /// Read or modify weldment cut-list item properties.
    Cutlist {
        #[command(subcommand)]
        action: CutlistAction,
    },
    /// Inspect document configurations.
    Configs {
        #[command(subcommand)]
        action: ConfigsAction,
    },
    /// Read, create, update, or remove 3rd-party streams and storage stores.
    Thirdparty {
        #[command(subcommand)]
        action: ThirdPartyAction,
    },
    /// Generate a Bill of Materials (BOM) tree using TOML rules.
    Bom {
        /// Path to the entry SolidWorks file (.SLDDRW, .SLDASM, or .SLDPRT).
        file: PathBuf,
        /// Optional TOML BOM rules file (defaults to built-in ERP standard rules).
        #[arg(long)]
        rules: Option<PathBuf>,
        /// Additional directories to search for referenced parts/assemblies.
        #[arg(long = "search-dir")]
        search_dirs: Vec<PathBuf>,
        /// Maximum recursion depth (0 = root only, 1 = direct children, omit = unlimited).
        #[arg(long)]
        max_depth: Option<usize>,
        /// Explicit root configuration name to activate.
        #[arg(long = "config")]
        config_name: Option<String>,
        /// Disable weldment cut-list expansion.
        #[arg(long)]
        no_cutlists: bool,
        /// Output complete BOM and diagnostics as JSON instead of an ASCII tree.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PropsAction {
    /// List global or configuration-specific custom properties.
    List {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Configuration index (0-based). Omit for global file properties.
        #[arg(long)]
        config: Option<i32>,
        /// Output as JSON instead of plain key=value lines.
        #[arg(long)]
        json: bool,
    },
    /// Set or update a custom property in a modern (2015+) SolidWorks file.
    Set {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Property name.
        name: String,
        /// Property value.
        value: String,
        /// Configuration index (0-based). Omit to edit global file properties.
        #[arg(long)]
        config: Option<i32>,
        /// Property value type.
        #[arg(long = "type", value_enum, default_value_t = CliPropType::Text)]
        prop_type: CliPropType,
        /// Output file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Remove a custom property from a modern (2015+) SolidWorks file.
    Remove {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Property name to remove.
        name: String,
        /// Configuration index (0-based). Omit to edit global file properties.
        #[arg(long)]
        config: Option<i32>,
        /// Output file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum RefsAction {
    /// List all external document references found in the file.
    List {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Replace an external document path across all reference streams.
    Replace {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Existing external Windows path to match (case-insensitively).
        old_path: String,
        /// Replacement Windows path.
        new_path: String,
        /// Output file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Output replacement summary as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum CutlistAction {
    /// List weldment cut-list items and their properties.
    List {
        /// Path to the SolidWorks part file.
        file: PathBuf,
        /// Configuration index (0-based, defaults to 0).
        #[arg(long, default_value_t = 0)]
        config: i32,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set or add a custom property on a weldment cut-list item.
    Set {
        /// Path to the SolidWorks part file.
        file: PathBuf,
        /// Exact cut-list feature name (as shown by `openswx cutlist list`).
        item: String,
        /// Property name.
        name: String,
        /// Property value.
        value: String,
        /// Index of a configuration with the item (0-based, defaults to 0). The edit
        /// applies to all configurations with the item.
        #[arg(long, default_value_t = 0)]
        config: i32,
        /// Property value type.
        #[arg(long = "type", value_enum, default_value_t = CliPropType::Text)]
        prop_type: CliPropType,
        /// Output file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Remove a custom property from a weldment cut-list item.
    Remove {
        /// Path to the SolidWorks part file.
        file: PathBuf,
        /// Exact cut-list feature name.
        item: String,
        /// Property name to remove.
        name: String,
        /// Index of a configuration with the item (0-based, defaults to 0). The edit
        /// applies to all configurations with the item.
        #[arg(long, default_value_t = 0)]
        config: i32,
        /// Output file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigsAction {
    /// List all configurations in a SolidWorks part or assembly.
    List {
        /// Path to the SolidWorks file.
        file: PathBuf,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ThirdPartyAction {
    /// List 3rd-party streams (ThirdPty) and storage stores (ThirdPtyStore).
    List {
        /// Path to the SolidWorks file (modern 2015+ or legacy OLE2).
        file: PathBuf,
        /// Output as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read a 3rd-party stream or a substream inside a storage store.
    Get {
        /// Path to the SolidWorks file (modern 2015+ or legacy OLE2).
        file: PathBuf,
        /// Stream name (or relative substream path when `--store` is specified).
        name: String,
        /// Optional 3rd-party storage store name (`Get3rdPartyStorageStore`).
        #[arg(long)]
        store: Option<String>,
        /// Write raw bytes to this file instead of printing UTF-8/summary to stdout.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Create or update a 3rd-party stream or a substream inside a storage store.
    Set {
        /// Path to the modern (2015+) SolidWorks file.
        file: PathBuf,
        /// Stream name (or relative substream path when `--store` is specified).
        name: String,
        /// Optional 3rd-party storage store name (`Get3rdPartyStorageStore`).
        #[arg(long)]
        store: Option<String>,
        /// Read raw payload bytes from this input file.
        #[arg(long, conflicts_with = "text")]
        input: Option<PathBuf>,
        /// UTF-8 text payload to store.
        #[arg(long, conflicts_with = "input")]
        text: Option<String>,
        /// Output SolidWorks file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Remove a 3rd-party stream, an entire storage store, or a substream inside a store.
    Remove {
        /// Path to the modern (2015+) SolidWorks file.
        file: PathBuf,
        /// Stream name, or relative substream path when `--store` is set.
        /// Omit `name` and pass `--store` alone to delete the entire storage store.
        name: Option<String>,
        /// Optional 3rd-party storage store name (`Delete3rdPartyStorageStore`).
        #[arg(long)]
        store: Option<String>,
        /// Output SolidWorks file path. Defaults to overwriting the input file in place.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliPropType {
    Text,
    Int,
    Float,
    Bool,
    Date,
}

impl From<CliPropType> for PropertyTypeArg {
    fn from(value: CliPropType) -> Self {
        match value {
            CliPropType::Text => Self::Text,
            CliPropType::Int => Self::Int,
            CliPropType::Float => Self::Float,
            CliPropType::Bool => Self::Bool,
            CliPropType::Date => Self::Date,
        }
    }
}

fn dispatch(cli: Cli) -> Result<String, String> {
    match cli.command {
        Command::Dump { file, compact } => run_dump(&file, compact),
        Command::Props { action } => match action {
            PropsAction::List { file, config, json } => run_props_list(&file, config, json),
            PropsAction::Set {
                file,
                name,
                value,
                config,
                prop_type,
                output,
            } => run_props_set(
                &file,
                &name,
                &value,
                config,
                prop_type.into(),
                output.as_deref(),
            ),
            PropsAction::Remove {
                file,
                name,
                config,
                output,
            } => run_props_remove(&file, &name, config, output.as_deref()),
        },
        Command::Refs { action } => match action {
            RefsAction::List { file, json } => run_refs_list(&file, json),
            RefsAction::Replace {
                file,
                old_path,
                new_path,
                output,
                json,
            } => run_refs_replace(&file, &old_path, &new_path, output.as_deref(), json),
        },
        Command::Cutlist { action } => dispatch_cutlist(action),
        Command::Configs { action } => match action {
            ConfigsAction::List { file, json } => run_configs_list(&file, json),
        },
        Command::Thirdparty { action } => dispatch_thirdparty(action),
        Command::Bom {
            file,
            rules,
            search_dirs,
            max_depth,
            config_name,
            no_cutlists,
            json,
        } => run_bom(
            &file,
            rules.as_deref(),
            &search_dirs,
            max_depth,
            config_name.as_deref(),
            no_cutlists,
            json,
        ),
    }
}

fn dispatch_cutlist(action: CutlistAction) -> Result<String, String> {
    match action {
        CutlistAction::List { file, config, json } => run_cutlist_list(&file, config, json),
        CutlistAction::Set {
            file,
            item,
            name,
            value,
            config,
            prop_type,
            output,
        } => run_cutlist_set(
            &file,
            config,
            &item,
            &name,
            &value,
            prop_type.into(),
            output.as_deref(),
        ),
        CutlistAction::Remove {
            file,
            item,
            name,
            config,
            output,
        } => run_cutlist_remove(&file, config, &item, &name, output.as_deref()),
    }
}

fn dispatch_thirdparty(action: ThirdPartyAction) -> Result<String, String> {
    match action {
        ThirdPartyAction::List { file, json } => run_thirdparty_list(&file, json),
        ThirdPartyAction::Get {
            file,
            name,
            store,
            output,
        } => run_thirdparty_get(&file, &name, store.as_deref(), output.as_deref()),
        ThirdPartyAction::Set {
            file,
            name,
            store,
            input,
            text,
            output,
        } => run_thirdparty_set(
            &file,
            &name,
            store.as_deref(),
            input.as_deref(),
            text.as_deref(),
            output.as_deref(),
        ),
        ThirdPartyAction::Remove {
            file,
            name,
            store,
            output,
        } => run_thirdparty_remove(&file, name.as_deref(), store.as_deref(), output.as_deref()),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(output) => {
            if !output.is_empty() {
                println!("{output}");
            }
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dump_props_and_refs_subcommands() {
        let cli = Cli::try_parse_from(["openswx", "dump", "part.SLDPRT", "--compact"]).unwrap();
        assert!(matches!(cli.command, Command::Dump { compact: true, .. }));

        let cli = Cli::try_parse_from([
            "openswx",
            "props",
            "set",
            "part.SLDPRT",
            "Weight",
            "12.5",
            "--config",
            "0",
            "--type",
            "float",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Props {
                action: PropsAction::Set {
                    config: Some(0),
                    prop_type: CliPropType::Float,
                    ..
                }
            }
        ));

        let cli = Cli::try_parse_from([
            "openswx",
            "refs",
            "replace",
            "assy.SLDASM",
            r"C:\Old.SLDPRT",
            r"D:\New.SLDPRT",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Refs {
                action: RefsAction::Replace { json: true, .. }
            }
        ));

        let cli =
            Cli::try_parse_from(["openswx", "configs", "list", "part.SLDPRT", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Configs {
                action: ConfigsAction::List { json: true, .. }
            }
        ));
    }
}

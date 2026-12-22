use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "se", version, about, long_about = None)]
pub struct Cli {
    /// Edit files in place. With an attached extension (`-i=.bak`) the original
    /// is backed up first. The extension uses `=` so the program argument is
    /// never mistaken for the backup suffix.
    #[arg(short = 'i', num_args = 0..=1, require_equals = true, default_missing_value = "", value_name = "SUFFIX")]
    pub in_place: Option<String>,

    /// Read the program from FILE. Every positional argument is then an input.
    #[arg(short = 'f', value_name = "FILE")]
    pub program_file: Option<PathBuf>,

    /// Set an awk variable before BEGIN runs. May be repeated.
    #[arg(short = 'v', value_name = "NAME=VALUE", value_parser = parse_assignment)]
    pub variables: Vec<(String, String)>,

    /// Exit 1 when the program printed nothing and edited nothing, like grep.
    #[arg(long)]
    pub exit_status: bool,

    /// Search directories, respecting .gitignore and skipping hidden and binary
    /// files. Without a FILE, search the current directory. Implies -H.
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// With -r, visit only files matching GLOB, or none matching !GLOB. May be
    /// repeated.
    #[arg(short = 'g', long, value_name = "GLOB", requires = "recursive")]
    pub glob: Vec<String>,

    /// With -r, include hidden files. `.git` is always skipped.
    #[arg(long, requires = "recursive")]
    pub hidden: bool,

    /// With -r, include files excluded by .gitignore.
    #[arg(long, requires = "recursive")]
    pub no_ignore: bool,

    /// Prefix what `p` and `=` print with FILE:LINE:.
    #[arg(short = 'H', long)]
    pub locations: bool,

    /// Show edits as a unified diff instead of making them.
    #[arg(long, conflicts_with_all = ["in_place", "watch"])]
    pub diff: bool,

    /// Serve AI agents over the Model Context Protocol on standard input and
    /// output. Operands are the directories they may use; default: the current
    /// one.
    #[arg(long, conflicts_with_all = ["in_place", "watch", "recursive", "diff", "program_file", "locations", "exit_status"])]
    pub mcp: bool,

    /// With --mcp, offer no tool that can change files.
    #[arg(long, requires = "mcp")]
    pub read_only: bool,

    /// Accepted for sed compatibility; se only prints when the program asks it to
    #[arg(short = 'n')]
    pub no_autoprint: bool,

    /// Accepted for compatibility; extended regular expressions are the default
    #[arg(short = 'E')]
    pub extended_regexp: bool,

    /// Watch a file and re-run the program when it changes (macOS only).
    #[arg(short = 'w', conflicts_with = "in_place")]
    pub watch: bool,

    /// Write the se(1) manual source to standard output.
    #[arg(long, conflicts_with = "install_man")]
    pub print_man: bool,

    /// Install se(1) under DIR, or under the user data directory when omitted.
    #[arg(long, value_name = "DIR", num_args = 0..=1)]
    pub install_man: Option<Option<PathBuf>>,

    /// Pipeline script to execute (for example `x/error/ p`), then input files. `-`
    /// names standard input. A program that *begins* with the `-` collapse
    /// operator must be preceded by `--` so clap does not read it as an option,
    /// e.g. `se -- '- p' file`.
    #[arg(
        value_names = ["PROGRAM", "FILE"],
        required_unless_present_any = ["print_man", "install_man", "program_file", "mcp"]
    )]
    pub operands: Vec<PathBuf>,
}

fn parse_assignment(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("expected NAME=VALUE")?;
    Ok((name.to_owned(), value.to_owned()))
}

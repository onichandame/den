use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "den",
    version,
    about = "Local-first semantic search and Git index management",
    long_about = "Den indexes Git-tracked knowledge files locally and provides\n\
                  semantic search for agents and users. The index is a\n\
                  rebuildable derivative; Git remains the source of truth.",
    arg_required_else_help = true,
    disable_help_subcommand = false
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Install or inspect the repository pre-commit hook.
    InstallHook(InstallHookArgs),

    /// Index tracked knowledge files from the current checkout or staged tree.
    Index(IndexArgs),

    /// Search the local index and print ranked document excerpts.
    Search(SearchArgs),

    /// Open a document or search result with source context.
    Open(OpenArgs),

    /// Delete and rebuild the local derivative index from Git files.
    Rebuild(RebuildArgs),

    /// Report local index state and whether it is stale relative to Git.
    Status(StatusArgs),
}

#[derive(Debug, Args)]
struct InstallHookArgs {
    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Replace an existing den-managed hook instead of refusing to overwrite it.
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct IndexArgs {
    /// Read exact staged blobs instead of worktree files.
    #[arg(long, conflicts_with = "all")]
    staged: bool,

    /// Re-index all files selected by the den Git attribute.
    #[arg(long)]
    all: bool,

    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Print machine-readable JSON instead of terminal progress output.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SearchArgs {
    /// Natural-language or exact-text query.
    #[arg(value_name = "QUERY", required = true)]
    query: String,

    /// Maximum number of ranked results to return.
    #[arg(short = 'n', long, default_value_t = 10, value_name = "COUNT")]
    limit: usize,

    /// Restrict the search to a repository-relative path prefix.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,

    /// Select a search signal for the backend placeholder.
    #[arg(long, value_enum, default_value_t = SearchMode::Hybrid)]
    mode: SearchMode,

    /// Print machine-readable JSON results.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SearchMode {
    /// Combine lexical and semantic ranking.
    Hybrid,
    /// Match exact terms, paths, identifiers, and formulas.
    Lexical,
    /// Match conceptual similarity using embeddings.
    Semantic,
}

#[derive(Debug, Args)]
struct OpenArgs {
    /// Repository-relative path or result identifier to open.
    #[arg(value_name = "DOCUMENT")]
    document: String,

    /// Start output at this 1-based line number.
    #[arg(long, default_value_t = 1, value_name = "LINE")]
    line: usize,

    /// Number of source lines to show.
    #[arg(long, default_value_t = 40, value_name = "COUNT")]
    lines: usize,

    /// Print machine-readable JSON source context.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RebuildArgs {
    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Keep the existing index if it is already present.
    #[arg(long)]
    no_delete: bool,

    /// Print machine-readable JSON status.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Repository root. Defaults to discovery from the current directory.
    #[arg(long, value_name = "PATH")]
    repo: Option<String>,

    /// Print machine-readable JSON status.
    #[arg(long)]
    json: bool,
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::InstallHook(args) => placeholder("install-hook", format!("{args:?}")),
        Command::Index(args) => placeholder("index", format!("{args:?}")),
        Command::Search(args) => placeholder("search", format!("{args:?}")),
        Command::Open(args) => placeholder("open", format!("{args:?}")),
        Command::Rebuild(args) => placeholder("rebuild", format!("{args:?}")),
        Command::Status(args) => placeholder("status", format!("{args:?}")),
    }
}

fn placeholder(command: &str, arguments: String) {
    eprintln!("den: `{command}` is not implemented yet");
    eprintln!("parsed arguments: {arguments}");
}

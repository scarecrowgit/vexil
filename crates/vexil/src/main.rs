//! `vexil`: the single binary (docs/dev/crates.md, docs/design/09-operations.md).

mod admin;
mod env;
mod serve;
mod ui;

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "vexil",
    version,
    about = "Self-hosted, Flagsmith-compatible feature flags"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the listeners: runtime (:8080), admin + UI (:8081), metrics (:9090).
    Serve {
        #[arg(long, value_enum, env = "VEXIL_MODE", default_value = "all")]
        mode: serve::Mode,
    },
    /// Apply database migrations (run as the schema owner, e.g. a pre-upgrade Job).
    Migrate,
    /// Create the first owner invite and print its link.
    Bootstrap {
        #[arg(long)]
        email: String,
        /// Invite lifetime, e.g. `72h`.
        #[arg(long, default_value = "72h", value_parser = env::parse_duration)]
        ttl: Duration,
    },
    /// API tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Import from another system.
    Import {
        #[command(subcommand)]
        command: ImportCommand,
    },
    /// Export one project as JSON (05-admin-api.md, export/import format).
    #[cfg(feature = "admin")]
    Export {
        /// Project slug.
        project: String,
        /// Output file; `-` for stdout.
        #[arg(long, short, default_value = "-")]
        out: String,
    },
    /// Import a project from a JSON export.
    #[cfg(feature = "admin")]
    ImportJson {
        /// Input file; `-` for stdin.
        file: String,
        /// `merge` keeps objects that are not in the file; `replace` removes them.
        #[arg(long, default_value = "merge", value_parser = ["merge", "replace"])]
        mode: String,
    },
    /// Compare Flagsmith and Vexil responses (08-migration.md §2).
    #[cfg(feature = "import")]
    Shadow(vexil_import::cli::ShadowArgs),
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Create a service token (creating the service account if missing); prints only the token.
    CreateService {
        /// Service account name (one per agent).
        #[arg(long)]
        name: String,
        /// Role ceiling: admin, editor, toggler or viewer.
        #[arg(long, default_value = "viewer")]
        max_role: String,
        /// Read-only token (implied for `viewer`).
        #[arg(long)]
        read_only: bool,
    },
}

#[derive(Subcommand)]
enum ImportCommand {
    /// Import projects, environments, flags, segments and overrides from a Flagsmith database.
    #[cfg(feature = "import")]
    Flagsmith(vexil_import::cli::ImportFlagsmithArgs),
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    let pretty = env::var("VEXIL_LOG_FORMAT").is_some_and(|f| f.eq_ignore_ascii_case("pretty"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if pretty {
        builder.init();
    } else {
        builder
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .init();
    }
}

async fn main_pool() -> Result<sqlx::PgPool> {
    let url = env::database_url()?;
    vexil_store::connect(&url, 4)
        .await
        .context("connecting to the database")
}

async fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Serve { mode } => {
            serve::run(mode).await?;
        }
        Command::Migrate => {
            let pool = main_pool().await?;
            vexil_store::migrate(&pool).await.context("migrating")?;
            tracing::info!("migrations applied");
        }
        Command::Bootstrap { email, ttl } => {
            let pool = main_pool().await?;
            let link = admin::bootstrap(&pool, &email, ttl).await?;
            println!("{link}");
        }
        Command::Token {
            command:
                TokenCommand::CreateService {
                    name,
                    max_role,
                    read_only,
                },
        } => {
            let pool = main_pool().await?;
            let token = admin::create_service_token(&pool, &name, &max_role, read_only).await?;
            println!("{token}");
        }
        #[cfg(feature = "import")]
        Command::Import {
            command: ImportCommand::Flagsmith(args),
        } => {
            let pool = main_pool().await?;
            let code = vexil_import::cli::run_import(&pool, &args).await?;
            return Ok(ExitCode::from(code.clamp(0, 255) as u8));
        }
        #[cfg(not(feature = "import"))]
        Command::Import { command } => match command {},
        #[cfg(feature = "admin")]
        Command::Export { project, out } => {
            let pool = main_pool().await?;
            let doc = vexil_admin::export_project(&pool, &project).await?;
            let text = serde_json::to_string_pretty(&doc)?;
            if out == "-" {
                println!("{text}");
            } else {
                std::fs::write(&out, text).with_context(|| format!("writing {out}"))?;
            }
        }
        #[cfg(feature = "admin")]
        Command::ImportJson { file, mode } => {
            let text = if file == "-" {
                std::io::read_to_string(std::io::stdin())?
            } else {
                std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?
            };
            let doc: serde_json::Value =
                serde_json::from_str(&text).context("parsing export JSON")?;
            let pool = main_pool().await?;
            let report = vexil_admin::import_project(&pool, &doc, &mode).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        #[cfg(feature = "import")]
        Command::Shadow(args) => {
            let code = vexil_import::cli::run_shadow(&args).await?;
            return Ok(ExitCode::from(code.clamp(0, 255) as u8));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    // Before any thread exists: `*_FILE` secrets become plain variables.
    if let Err(e) = env::apply_file_vars() {
        eprintln!("error: {e:#}");
        return ExitCode::from(2);
    }
    let cli = Cli::parse();
    init_tracing();
    for v in env::unknown_vars() {
        tracing::warn!(variable = %v, "unknown VEXIL_* variable (typo?)");
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "fatal");
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

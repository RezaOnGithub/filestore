//! `filestore`: command-line entry point and HTTP server.

mod api;
mod auth;
mod web;
mod worker;

use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use filestore::scan::{self, Hooks, Operation, Progress, ScanRequest, Target, TargetKind};
use filestore::extract::ExtractorRequest;
use filestore::links::{self, Submission};
use filestore::{Catalog, advise, pathenc, project};

#[derive(Parser)]
#[command(name = "filestore", version, about = "Filestore prototype: file evidence, presence checks, and Lineages")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a catalog for a scan root. The catalog must be outside the root.
    Init {
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        root: PathBuf,
    },
    /// Serve the web UI and HTTP API (creates the catalog if --root is given).
    Serve {
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long, default_value = "127.0.0.1:7878")]
        listen: SocketAddr,
        /// Serve the web UI from this directory instead of the built-in copy
        /// (for UI development).
        #[arg(long)]
        web: Option<PathBuf>,
    },
    /// Run one scan in the foreground.
    Scan {
        #[arg(long)]
        catalog: PathBuf,
        /// inventory, verify, or check
        operation: String,
        /// Root-relative paths; the whole root when omitted.
        paths: Vec<PathBuf>,
        /// Descendant-directory levels for directory targets (default: unlimited).
        #[arg(long)]
        depth: Option<u32>,
        /// Also run this extractor (verify only), with optional settings as
        /// a JSON object, e.g. `thumbnail` or `thumbnail={"size":128}`.
        #[arg(long = "extractor", value_name = "NAME[=SETTINGS]")]
        extractors: Vec<String>,
    },
    /// Submit a link statement (JSON Lines) from standard input; it is
    /// accepted or rejected whole (doc/API.md, "Link statements").
    Link {
        #[arg(long)]
        catalog: PathBuf,
    },
    /// Rebuild the occurrence projection from published scans.
    Rebuild {
        #[arg(long)]
        catalog: PathBuf,
    },
    /// Print the advisors' current suggestions.
    Suggest {
        #[arg(long)]
        catalog: PathBuf,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Init { catalog, root } => {
            Catalog::init(&catalog, &root)?;
            warn_if_exposed(&catalog)?;
            println!("initialized {} for root {}", catalog.display(), root.display());
            Ok(())
        }
        Cmd::Serve {
            catalog,
            root,
            listen,
            web,
        } => serve(catalog, root, listen, web),
        Cmd::Scan {
            catalog,
            operation,
            paths,
            depth,
            extractors,
        } => cli_scan(&catalog, &operation, &paths, depth, &extractors),
        Cmd::Link { catalog } => cli_link(&catalog),
        Cmd::Rebuild { catalog } => {
            let cat = open_catalog(&catalog)?;
            let before = project::snapshot(&cat.conn)?;
            let t = Instant::now();
            project::rebuild(&cat.conn)?;
            let after = project::snapshot(&cat.conn)?;
            let count = |table: &str| -> Result<i64> {
                Ok(cat.conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
            };
            println!(
                "rebuilt {} occurrences and {} bundle checks in {:.2?}; {}",
                count("occurrences")?,
                count("bundle_checks")?,
                t.elapsed(),
                if before == after { "identical to the incremental projection" } else { "DIFFERS from the incremental projection" }
            );
            Ok(())
        }
        Cmd::Suggest { catalog } => {
            let cat = open_catalog(&catalog)?;
            for s in advise::suggestions(&cat)? {
                println!("[{}] {} ({} evidence item(s))", s.advisor, s.title, s.evidence_total);
                println!("    {}", s.reason);
                for e in s.evidence.iter().take(3) {
                    println!("    - {}: {}", e.path, e.detail);
                }
            }
            Ok(())
        }
    }
}

/// Open a catalog, warning if other users can read it.
fn open_catalog(dir: &Path) -> Result<Catalog> {
    let cat = Catalog::open(dir)?;
    warn_if_exposed(cat.dir())?;
    Ok(cat)
}

/// A new catalog directory is private (mode 0700), but an existing one may
/// not be. Say so; existing catalogs keep working, and nothing is changed.
fn warn_if_exposed(dir: &Path) -> Result<()> {
    let mode = std::fs::metadata(dir)
        .with_context(|| format!("examining {}", dir.display()))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        eprintln!(
            "warning: the catalog directory {} is accessible to other users (mode {mode:03o}), who can read \
             its paths, sizes, tags, and content digests; run `chmod 700 {}`",
            dir.display(),
            dir.display()
        );
    }
    Ok(())
}

struct CliHooks(std::cell::Cell<Instant>);

impl Hooks for CliHooks {
    fn progress(&self, p: &Progress) {
        if self.0.get().elapsed() >= Duration::from_secs(1) {
            self.0.set(Instant::now());
            eprintln!(
                "  {} dirs, {} entries, {} files read, {:.1} MiB, {} problem(s) — {}",
                p.dirs_listed,
                p.entries_seen,
                p.files_read,
                p.bytes_read as f64 / 1048576.0,
                p.problems,
                p.current
            );
        }
    }
}

fn cli_scan(catalog: &Path, operation: &str, paths: &[PathBuf], depth: Option<u32>, extractors: &[String]) -> Result<()> {
    let cat = open_catalog(catalog)?;
    let operation = Operation::parse(operation)?;
    let extractors = extractors
        .iter()
        .map(|arg| {
            let (name, settings) = arg.split_once('=').unwrap_or((arg, "{}"));
            let config = serde_json::from_str(settings)
                .with_context(|| format!("the settings of --extractor {name} are not JSON: {settings}"))?;
            Ok(ExtractorRequest { name: name.to_owned(), config })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut targets = Vec::new();
    for p in paths {
        let bytes = p.as_os_str().as_bytes();
        let bytes = bytes.strip_prefix(b"./").unwrap_or(bytes);
        let bytes = if bytes == b"." { b"".as_slice() } else { bytes.strip_suffix(b"/").unwrap_or(bytes) };
        let is_dir = bytes.is_empty() || cat.root().join(p).symlink_metadata().map(|m| m.is_dir()).unwrap_or(false);
        targets.push(Target {
            path: pathenc::encode(bytes),
            kind: if is_dir { TargetKind::Dir } else { TargetKind::File },
            depth: if is_dir { depth } else { None },
            compare_blob: None,
            manifests: Vec::new(),
        });
    }
    if targets.is_empty() {
        targets.push(Target {
            path: String::new(),
            kind: TargetKind::Dir,
            depth,
            compare_blob: None,
            manifests: Vec::new(),
        });
    }
    let r = scan::submit(&cat.conn, &ScanRequest { operation, targets, extractors, bundle: None }, None)?;
    let t = Instant::now();
    let out = scan::run(&cat, r.id, &CliHooks(std::cell::Cell::new(Instant::now())))?;
    println!(
        "scan #{} {}: {} in {:.2?}{}",
        out.scan_id,
        operation.as_str(),
        out.outcome,
        t.elapsed(),
        out.error.map(|e| format!(" — {e}")).unwrap_or_default()
    );
    println!("{}", serde_json::to_string_pretty(&out.summary["counts"])?);
    if out.summary["gaps"].as_u64().unwrap_or(0) > 0 {
        println!("gaps: {}", out.summary["gaps_by_code"]);
    }
    Ok(())
}

/// Submit the statement on standard input. Prints the accepted statement
/// as JSON; a rejection lists its first failures (at most 1,000) and exits
/// with status 1.
fn cli_link(catalog: &Path) -> Result<()> {
    let cat = open_catalog(catalog)?;
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("reading the statement from standard input")?;
    match links::submit(&cat.conn, &text)? {
        Submission::Accepted(a) => {
            println!("{}", serde_json::to_string_pretty(&a)?);
            Ok(())
        }
        Submission::Rejected(r) => {
            let mut lines: Vec<String> =
                r.failures.iter().map(|f| format!("  line {}: {}: {}", f.line, f.reason, f.message)).collect();
            if r.total > r.failures.len() {
                lines.push(format!("  and {} more failures", r.total - r.failures.len()));
            }
            bail!(
                "the statement was rejected and nothing was recorded; {} line(s) failed:\n{}",
                r.lines,
                lines.join("\n")
            )
        }
    }
}

fn serve(catalog: PathBuf, root: Option<PathBuf>, listen: SocketAddr, web: Option<PathBuf>) -> Result<()> {
    if !Catalog::exists(&catalog) {
        let Some(root) = root else {
            bail!("{} has no catalog; pass --root to create one", catalog.display());
        };
        Catalog::init(&catalog, &root)?;
        eprintln!("initialized catalog {} for root {}", catalog.display(), root.display());
    } else if root.is_some() {
        eprintln!("note: --root is ignored; the catalog already has a root");
    }
    let cat = open_catalog(&catalog)?;
    if cat.recovered > 0 {
        eprintln!("recovered {} interrupted scan(s) as abandoned", cat.recovered);
    }
    if cat.swept > 0 {
        eprintln!("removed {} orphaned artifact file(s)", cat.swept);
    }
    eprintln!("catalog {}  root {}", cat.dir().display(), cat.root().display());
    let token = auth::load_or_create(cat.dir())?;
    let handle = worker::spawn(cat)?;

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .with_context(|| format!("binding {listen}"))?;
        let addr = listener.local_addr()?;
        eprintln!("Filestore is listening on {addr}. Open this URL to use it:");
        eprintln!("  http://{addr}/#token={token}");
        let app = axum::Router::new()
            .merge(api::router(handle.clone()))
            .merge(web::router(web))
            .layer(axum::middleware::from_fn_with_state(auth::Auth::new(token), auth::guard));
        let h = handle.clone();
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("installing a SIGTERM handler");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
                shutdown(&h).await;
            })
            .await?;
        Ok(())
    })
}

/// On Ctrl-C or SIGTERM: cancel a running scan and wait briefly for it to
/// finalize, so completed work is published rather than left for recovery
/// as abandoned.
async fn shutdown(h: &worker::Handle) {
    let running = h.status().busy.map(|p| p.scan_id);
    if let Some(id) = running {
        eprintln!("cancelling scan #{id} before exit…");
        h.cancel(id);
        let deadline = Instant::now() + Duration::from_secs(30);
        while h.status().busy.is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

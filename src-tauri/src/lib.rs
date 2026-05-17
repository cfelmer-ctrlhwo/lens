// Lens crate root.

// Lens internal modules. Most are private; specific items are re-exported below
// for use by examples/* and integration tests.
pub mod adapters;
pub mod agent_activity;
pub mod event_id;
pub mod ingestion;
mod ipc;
pub mod pricing;
pub mod project_resolver;
pub mod storage;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use storage::Database;
use tauri::{Emitter, Manager};

use crate::pricing::PricingTable;
use crate::project_resolver::ProjectResolver;

/// Default projects.yaml shipped with the binary. Written to app_data_dir on
/// first launch if no user override exists, then ProjectResolver loads from
/// that on-disk copy so the user can edit it freely.
const DEFAULT_PROJECTS_YAML: &str = include_str!("../../projects.yaml");

/// Default pricing.yaml shipped with the binary. Same bootstrap pattern.
const DEFAULT_PRICING_YAML: &str = include_str!("../../pricing.yaml");

/// Bootstrap a config file in app_data_dir: if it doesn't exist, write the
/// bundled default. Returns the on-disk path either way. Errors silently fall
/// back to writing nothing — caller decides whether to use empty defaults.
fn bootstrap_config_file(app_data_dir: &Path, filename: &str, default_contents: &str) -> std::path::PathBuf {
    let target = app_data_dir.join(filename);
    if !target.exists() {
        match std::fs::write(&target, default_contents) {
            Ok(_) => eprintln!("[lens] Wrote default {} to {}", filename, target.display()),
            Err(e) => eprintln!("[lens] WARN: could not write default {}: {}", filename, e),
        }
    }
    target
}

/// Greet command — kept from the Tauri scaffold as a Rust↔React IPC bridge
/// smoke test. The placeholder UI calls this to confirm the bridge works
/// before any real Lens data exists. Will be removed once the timeline UI
/// supersedes the placeholder.
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

/// Spawn a background thread that watches `data_dir` for changes to
/// `projects.yaml` and `pricing.yaml`. On change, re-parse the YAML and swap
/// the inner value of the shared `Arc<RwLock<>>` so all adapters pick up the
/// new config on their NEXT parse call — no restart needed.
///
/// Failure modes are non-fatal: if the watcher can't start (notify error,
/// missing dir), we log a WARN and return. Lens still works without
/// hot-reload — the user just has to restart to pick up YAML edits.
///
/// Simple time-based debounce (200ms) handles the editor "save = multiple FS
/// events" case. A bad YAML edit is also non-fatal: we log the parse error
/// and keep the OLD value in the lock, so a typo in projects.yaml doesn't
/// suddenly bucket all events to Uncategorized.
fn spawn_yaml_watcher(
    data_dir: PathBuf,
    projects_yaml: PathBuf,
    pricing_yaml: PathBuf,
    shared_resolver: Arc<RwLock<ProjectResolver>>,
    shared_pricing: Arc<RwLock<PricingTable>>,
) {
    std::thread::spawn(move || {
        use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};

        const DEBOUNCE: Duration = Duration::from_millis(200);

        let (tx, rx) = channel();
        let mut watcher = match RecommendedWatcher::new(tx, Config::default()) {
            Ok(w) => w,
            Err(e) => {
                eprintln!(
                    "[lens] WARN: could not create YAML watcher ({}); hot-reload disabled",
                    e
                );
                return;
            }
        };

        if let Err(e) = watcher.watch(&data_dir, RecursiveMode::NonRecursive) {
            eprintln!(
                "[lens] WARN: could not start YAML watcher on {} ({}); hot-reload disabled",
                data_dir.display(),
                e
            );
            return;
        }

        eprintln!(
            "[lens] YAML hot-reload watcher started on {}",
            data_dir.display()
        );

        let mut last_processed = Instant::now() - Duration::from_secs(1);

        for res in rx {
            let Ok(event) = res else { continue };

            // Only react to modify/create/rename events. Pure metadata
            // (access time) changes are not interesting.
            let interesting = matches!(
                event.kind,
                notify::EventKind::Modify(_)
                    | notify::EventKind::Create(_)
                    | notify::EventKind::Remove(_)
            );
            if !interesting {
                continue;
            }

            // Debounce: editor saves usually emit 2-3 events in <50ms.
            if last_processed.elapsed() < DEBOUNCE {
                continue;
            }

            for path in &event.paths {
                if path == &projects_yaml {
                    match ProjectResolver::load_from_path(path) {
                        Ok(new_resolver) => match shared_resolver.write() {
                            Ok(mut w) => {
                                *w = new_resolver;
                                eprintln!(
                                    "[lens] Hot-reloaded projects.yaml from {}",
                                    path.display()
                                );
                                last_processed = Instant::now();
                            }
                            Err(e) => eprintln!(
                                "[lens] WARN: projects_yaml write lock poisoned ({}); keeping old value",
                                e
                            ),
                        },
                        Err(e) => eprintln!(
                            "[lens] WARN: could not reload projects.yaml from {} ({}); keeping old value",
                            path.display(),
                            e
                        ),
                    }
                } else if path == &pricing_yaml {
                    match PricingTable::load_from_path(path) {
                        Ok(new_pricing) => match shared_pricing.write() {
                            Ok(mut w) => {
                                *w = new_pricing;
                                eprintln!(
                                    "[lens] Hot-reloaded pricing.yaml from {}",
                                    path.display()
                                );
                                last_processed = Instant::now();
                            }
                            Err(e) => eprintln!(
                                "[lens] WARN: pricing_yaml write lock poisoned ({}); keeping old value",
                                e
                            ),
                        },
                        Err(e) => eprintln!(
                            "[lens] WARN: could not reload pricing.yaml from {} ({}); keeping old value",
                            path.display(),
                            e
                        ),
                    }
                }
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            // Open / initialize the Lens SQLite database.
            //
            // V1: per-user file under macOS app data dir
            // (~/Library/Application Support/com.cfelmer.lens/lens.db).
            // Falls back to an in-memory DB if directory creation fails — keeps
            // the app running with degraded persistence rather than panicking
            // at startup. The UI will report the in-memory state via
            // get_app_status so it's not silent.
            let data_dir = app
                .path()
                .app_data_dir()
                .map_err(|e| format!("could not resolve app_data_dir: {}", e))?;

            std::fs::create_dir_all(&data_dir).ok();
            let db_path = data_dir.join("lens.db");

            let db = match Database::open_path(&db_path) {
                Ok(db) => {
                    eprintln!("[lens] Opened SQLite database at {}", db_path.display());
                    db
                }
                Err(e) => {
                    eprintln!(
                        "[lens] WARN: could not open {} ({}). Falling back to in-memory store.",
                        db_path.display(),
                        e
                    );
                    Database::open_in_memory().expect("in-memory DB init must succeed")
                }
            };

            // Bootstrap user-editable config files. First launch writes the
            // shipped defaults; subsequent launches read whatever's on disk
            // so user edits persist.
            let projects_yaml_path =
                bootstrap_config_file(&data_dir, "projects.yaml", DEFAULT_PROJECTS_YAML);
            let pricing_yaml_path =
                bootstrap_config_file(&data_dir, "pricing.yaml", DEFAULT_PRICING_YAML);

            // Load YAML configs ONCE at startup. Failures fall back to ::empty()
            // with a loud log line — events still ingest, they just bucket to
            // "Uncategorized" and skip cost computation. Better degraded than
            // missing. Both types derive Clone so wrapping in Arc<RwLock<>>
            // lets the hot-reload watcher swap them at runtime without
            // restarting Lens.
            let project_resolver = match ProjectResolver::load_from_path(&projects_yaml_path) {
                Ok(r) => {
                    eprintln!(
                        "[lens] Loaded projects.yaml from {}",
                        projects_yaml_path.display()
                    );
                    r
                }
                Err(e) => {
                    eprintln!(
                        "[lens] WARN: could not load projects.yaml ({}); cwd → project resolution disabled, all events bucket to Uncategorized",
                        e
                    );
                    ProjectResolver::empty()
                }
            };
            let pricing = match PricingTable::load_from_path(&pricing_yaml_path) {
                Ok(p) => {
                    eprintln!(
                        "[lens] Loaded pricing.yaml from {}",
                        pricing_yaml_path.display()
                    );
                    p
                }
                Err(e) => {
                    eprintln!(
                        "[lens] WARN: could not load pricing.yaml ({}); cost computation disabled",
                        e
                    );
                    PricingTable::empty()
                }
            };

            let shared_resolver = Arc::new(RwLock::new(project_resolver));
            let shared_pricing = Arc::new(RwLock::new(pricing));

            // Spawn the YAML hot-reload watcher BEFORE the backfill so the
            // user's edits during the first backfill are also picked up.
            spawn_yaml_watcher(
                data_dir.clone(),
                projects_yaml_path,
                pricing_yaml_path,
                shared_resolver.clone(),
                shared_pricing.clone(),
            );

            let state = ipc::LensState::new(db);
            // Clone the shared Arc<Mutex<Database>> for the background ingestion
            // task to use. Tauri's State<T> uses its own internal Arc; this
            // second clone lets the spawned task hold a parallel reference.
            let db_for_ingestion = state.db.clone();
            app.manage(state);

            // Keep a handle so the spawned task can emit completion events
            // back to the React frontend (which subscribes via @tauri-apps/api/event).
            let app_handle = app.handle().clone();

            // Clone the shared Arcs for the move into spawn_blocking.
            let resolver_for_ingestion = shared_resolver.clone();
            let pricing_for_ingestion = shared_pricing.clone();

            // Spawn backfill + watch in a background thread. spawn_blocking is
            // the right call: both are synchronous (lock the Mutex around each
            // file's storage write) so they must NOT run on the tokio
            // single-threaded executor that the UI also uses.
            //
            // After backfill completes, the same thread transitions into watch
            // mode, which blocks indefinitely (processing fs events as they
            // arrive). The watcher lives for the duration of the Lens app.
            tauri::async_runtime::spawn_blocking(move || {
                use adapters::claude_code::ClaudeCodeAdapter;
                use adapters::codex::CodexAdapter;
                use ingestion::{IngestionPipeline, PipelineConfig};

                // Both adapters share the same Arc<RwLock<>> instances as the
                // hot-reload watcher. When the watcher swaps a new value into
                // the lock, the next parse() call snapshots the fresh data.
                let claude_adapter = ClaudeCodeAdapter::with_shared(
                    resolver_for_ingestion.clone(),
                    pricing_for_ingestion.clone(),
                );
                let codex_adapter = CodexAdapter::with_shared(
                    resolver_for_ingestion,
                    pricing_for_ingestion,
                );
                let pipeline = IngestionPipeline::new(
                    db_for_ingestion,
                    vec![Box::new(claude_adapter), Box::new(codex_adapter)],
                    PipelineConfig::defaults_for_claude_code_and_codex(),
                );

                // Phase 1: backfill existing files
                eprintln!("[lens] Starting backfill of ~/.claude/projects and ~/.codex/sessions...");
                let started = std::time::Instant::now();
                match pipeline.backfill() {
                    Ok(report) => {
                        let duration_s = started.elapsed().as_secs_f32();
                        eprintln!(
                            "[lens] Backfill complete in {:.1}s: {} files scanned ({} skipped active, {} skipped subagent), {} inserted, {} updated, {} unchanged, {} recoverable, {} fatal",
                            duration_s,
                            report.files_scanned,
                            report.files_skipped_active,
                            report.files_skipped_subagent,
                            report.events_inserted,
                            report.events_updated,
                            report.events_unchanged,
                            report.recoverable_issues,
                            report.fatal_issues,
                        );
                        let payload = serde_json::json!({
                            "duration_s": duration_s,
                            "files_scanned": report.files_scanned,
                            "events_inserted": report.events_inserted,
                            "events_updated": report.events_updated,
                            "events_unchanged": report.events_unchanged,
                            "recoverable_issues": report.recoverable_issues,
                            "fatal_issues": report.fatal_issues,
                        });
                        let _ = app_handle.emit("lens:backfill-complete", payload);
                    }
                    Err(e) => {
                        eprintln!("[lens] Backfill failed: {}", e);
                        let _ = app_handle.emit(
                            "lens:backfill-error",
                            serde_json::json!({ "error": e.to_string() }),
                        );
                        // Still try to start watch mode even if backfill fails
                    }
                }

                // Phase 2: live watch mode — blocks forever, processing new
                // files as they appear. The callback emits a Tauri event so the
                // React frontend can refresh without polling.
                let watch_handle = app_handle.clone();
                eprintln!("[lens] Starting live filesystem watch mode...");
                match pipeline.watch(move |event_id, project, tool| {
                    let payload = serde_json::json!({
                        "event_id": event_id,
                        "project": project,
                        "tool": tool,
                    });
                    let _ = watch_handle.emit("lens:watch-event", payload);
                }) {
                    Ok(()) => eprintln!("[lens] Watch mode exited cleanly"),
                    Err(e) => eprintln!("[lens] Watch mode error: {}", e),
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            greet,
            ipc::get_timeline,
            ipc::get_event_detail,
            ipc::count_events_per_project,
            ipc::count_issues_per_project,
            ipc::recent_issues,
            ipc::get_app_status,
            ipc::insert_demo_event,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

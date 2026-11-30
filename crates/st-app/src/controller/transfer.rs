//! Import and export (plan 6.6): the CSV lists and the JSON backup. File work runs on the io pool; the result comes
//! back as one event that sets the status line (CSV) or the Options message line (backup).

use super::*;
use st_store::files::Standing;
use st_store::transfer::{backup_holds, export_backup, export_csv, import_csv, parse_backup};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Which list a CSV export reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Favorites,
    History,
    Local,
}

impl ListKind {
    /// The save dialog's default file name (plan 4.6).
    pub fn default_name(self) -> &'static str {
        match self {
            ListKind::Favorites => "favorites.csv",
            ListKind::History => "history.csv",
            ListKind::Local => "local-stations.csv",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TransferKind {
    Csv,
    Backup,
    Batch,
}

pub(super) struct TransferDone {
    text: String,
    error: bool,
    /// A backup merge changed settings or lists.
    imported: bool,
    /// The favourites changed (CSV import).
    lists: bool,
    /// A batch Add station finished: show Local with this text held in the notice.
    local_added: bool,
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    st_store::files::atomic_write(path, bytes, true, &mut || Ok(())).map_err(|e| e.to_string())
}

/// A list as a backup carries it: `None` when its file is not there or could not be loaded, so that an empty list is
/// never written in the place of one that was not read (plan 6.6).
fn exported<T>(standing: Standing, empty: bool, rows: impl FnOnce() -> T) -> Option<T> {
    match standing {
        Standing::Unreadable => None,
        Standing::Absent if empty => None,
        _ => Some(rows()),
    }
}

/// Write the backup, unless a list that cannot be put in it would be lost from a backup already at `path`. Returns
/// the line to show and whether anything the user expected is missing.
fn write_backup(path: &Path, settings: &serde_json::Map<String, serde_json::Value>, bookmarks: &st_store::lists::Bookmarks, local: &st_store::lists::LocalStations, secrets: &[String]) -> Result<(String, bool), String> {
    let (b_state, l_state) = (bookmarks.standing(), local.standing());
    let (favorites, history) = (bookmarks.favorites(), bookmarks.history());
    let stations = local.rows();
    let marks = exported(b_state, favorites.is_empty() && history.is_empty(), || ((*favorites).clone(), (*history).clone()));
    let own = exported(l_state, stations.is_empty(), || (*stations).clone());
    let (old_marks, old_local) = match read_limited(path, st_core::security::MAX_IMPORT_BYTES) {
        Ok(bytes) => backup_holds(&bytes),
        Err(_) => (false, false),
    };
    let why = |state: Standing, file: &str| match state {
        Standing::Absent => format!("{file} is missing"),
        _ => format!("{file} could not be read"),
    };
    let mut lost = Vec::new();
    if (marks.is_none() || b_state == Standing::Replaced) && old_marks {
        lost.push(format!("Favorites and History ({})", why(b_state, "bookmarks.json")));
    }
    if (own.is_none() || l_state == Standing::Replaced) && old_local {
        lost.push(format!("Local stations ({})", why(l_state, "local.json")));
    }
    if !lost.is_empty() {
        return Err(format!("{} already holds {}. It was left unchanged; choose another file name.", path.display(), lost.join(" and ")));
    }
    let mut short = Vec::new();
    for (state, what, file) in [(b_state, "Favorites and History", "bookmarks.json"), (l_state, "Local stations", "local.json")] {
        match state {
            Standing::Unreadable => short.push(format!("WITHOUT {what} ({file} could not be read)")),
            Standing::Replaced => short.push(format!("{what} holds only what was saved since {file} could not be read")),
            Standing::Held | Standing::Absent => {}
        }
    }
    let doc = export_backup(settings, marks, own, secrets, unix_now());
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > st_core::security::MAX_IMPORT_BYTES {
        return Err("Backup exceeds the supported import size limit".into());
    }
    write_file(path, &bytes)?;
    Ok(if short.is_empty() {
        (format!("Exported to {}", path.display()), false)
    } else {
        (format!("Exported to {} \u{2014} {}", path.display(), short.join("; ")), true)
    })
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Controller {
    fn submit_io(&mut self, kind: TransferKind, job: impl FnOnce() -> TransferDone + Send + 'static) {
        let tx = self.tx.clone();
        let wrapped = move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or_else(|_| TransferDone {
                text: "The file operation stopped unexpectedly".into(),
                error: true,
                imported: false,
                lists: false,
                local_added: false,
            });
            let _ = tx.send(Event::Transfer(kind, result));
        };
        if self.io.submit(0, wrapped).is_err() {
            self.finish_transfer(kind);
            if matches!(kind, TransferKind::Backup) {
                self.data_msg = crate::pool::QUEUE_FULL.into();
            }
            self.set_status(crate::pool::QUEUE_FULL, true, None);
        } else {
            self.transfer_pending += 1;
        }
    }

    fn finish_transfer(&mut self, kind: TransferKind) {
        match kind {
            TransferKind::Csv => {}
            TransferKind::Backup => self.data_busy = false,
            TransferKind::Batch => self.batch_pending = false,
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn export_generated(
        &mut self,
        path: PathBuf,
        success: String,
        make: impl FnOnce() -> String + Send + 'static,
    ) {
        self.submit_io(TransferKind::Csv, move || {
            let result = write_file(&path, make().as_bytes());
            let (text, error) = match result {
                Ok(()) => (success, false),
                Err(e) => (format!("Could not save the export: {e}"), true),
            };
            TransferDone { text, error, imported: false, lists: false, local_added: false }
        });
    }

    /// Export Favorites, History or Local as CSV to `path` (`.csv` appended when missing).
    pub fn export_list_csv(&mut self, kind: ListKind, path: PathBuf) {
        let rows = match kind {
            ListKind::Favorites => self.d.bookmarks.favorites(),
            ListKind::History => self.d.bookmarks.history(),
            ListKind::Local => self.d.local.rows(),
        };
        if rows.is_empty() {
            self.set_status("Nothing to export \u{2014} the list is empty.", false, Some(5));
            return;
        }
        let path = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) { path } else { st_store::files::append_extension(path, "csv") };
        self.set_status(&format!("Exporting {} stations\u{2026}", n(rows.len())), false, None);
        let secrets = self.d.settings.secret_values();
        let host = self.d.host.clone();
        self.submit_io(TransferKind::Csv, move || {
            let labels = |key: &str| -> Option<String> { host.ids().iter().filter_map(|id| host.meta(id)).find_map(|m| m.extra_columns.iter().find(|c| c.key == key).map(|c| c.label.clone())) };
            let text = export_csv(&rows, &secrets, &labels);
            let (text, error) = match write_file(&path, text.as_bytes()) {
                Ok(()) => (format!("Exported {} station(s) \u{2192} {}", n(rows.len()), path.display()), false),
                Err(e) => (format!("\u{26a0} Export failed: {}", redact_text(&e, &secrets)), true),
            };
            TransferDone { text, error, imported: false, lists: false, local_added: false }
        });
    }

    /// Import a Favorites CSV (needs a URL column; invalid rows are skipped and counted).
    pub fn import_favorites_csv(&mut self, path: PathBuf) {
        self.set_status("Reading station file\u{2026}", false, None);
        let job = self.csv_import_job(path);
        self.submit_io(TransferKind::Csv, job);
    }

    /// The work of a Favorites CSV import.
    fn csv_import_job(&self, path: PathBuf) -> impl FnOnce() -> TransferDone + Send + 'static {
        let (bookmarks, secrets) = (self.d.bookmarks.clone(), self.d.settings.secret_values());
        move || {
            let done = |text: String, error: bool, lists: bool| TransferDone { text, error, imported: false, lists, local_added: false };
            let bytes = match read_limited(&path, st_core::security::MAX_IMPORT_BYTES) {
                Ok(b) => b,
                Err(e) => return done(format!("\u{26a0} Import failed: {}", redact_text(&e, &secrets)), true, false),
            };
            let parsed = match import_csv(&bytes) {
                Ok(p) => p,
                Err(e) => return done(format!("\u{26a0} {e}"), true, false),
            };
            let total = parsed.rows.len();
            match bookmarks.add_many(parsed.rows) {
                // every station in the file was already saved: say so instead of a bare "0"
                Ok(0) if total > 0 => done(format!("Nothing new: all {} stations are already in Favorites; {} invalid rows skipped", n(total), n(parsed.invalid)), false, false),
                Ok(added) => done(format!("Imported {} favorites; {} invalid rows skipped", n(added), n(parsed.invalid)), false, true),
                Err(e) => done(format!("\u{26a0} {}", redact_text(&e.to_string(), &secrets)), true, false),
            }
        }
    }

    /// Options: Export\u{2026} (JSON). The file name is used as given.
    pub fn export_backup_file(&mut self, path: PathBuf) {
        if self.data_busy {
            return;
        }
        self.data_busy = true;
        self.data_msg = "Exporting backup\u{2026}".into();
        let (settings, bookmarks, local) = (self.d.settings.export(), self.d.bookmarks.clone(), self.d.local.clone());
        let secrets = self.d.settings.secret_values();
        self.submit_io(TransferKind::Backup, move || {
            let (text, error) = match write_backup(&path, &settings, &bookmarks, &local, &secrets) {
                Ok(done) => done,
                Err(e) => (format!("Export failed: {}", redact_text(&e, &secrets)), true),
            };
            TransferDone { text, error, imported: false, lists: false, local_added: false }
        });
    }

    /// Options: Import\u{2026}. Lists merge without overwriting; the allow-listed settings are applied.
    pub fn import_backup_file(&mut self, path: PathBuf) {
        if self.data_busy {
            return;
        }
        self.data_busy = true;
        // a station list (CSV), not a backup: it is added to Favorites exactly like the Favorites menu's import
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) {
            self.data_msg = "Reading station file\u{2026}".into();
            let job = self.csv_import_job(path);
            self.submit_io(TransferKind::Backup, job);
            return;
        }
        self.data_msg = "Reading and validating backup\u{2026}".into();
        let (settings, bookmarks, local) = (self.d.settings.clone(), self.d.bookmarks.clone(), self.d.local.clone());
        let (files, secrets) = (self.d.files.clone(), self.d.settings.secret_values());
        self.submit_io(TransferKind::Backup, move || {
            let done = |text: String, error: bool, imported: bool| TransferDone { text, error, imported, lists: imported, local_added: false };
            let bytes = match read_limited(&path, st_core::security::MAX_IMPORT_BYTES) {
                Ok(b) => b,
                Err(e) => return done(format!("Import failed: {}", redact_text(&e, &secrets)), true, false),
            };
            let imp = match parse_backup(&bytes) {
                Ok(i) => i,
                Err(e) => {
                    let m = redact_text(&e.to_string(), &secrets);
                    return done(if m.contains("size limit") { m } else { format!("Import failed: {m}") }, true, false);
                }
            };
            let (mut fav_added, mut hist_added, mut loc_added) = (0usize, 0usize, 0usize);
            let mut merged = false;
            // Favorites and Local are two files: when a failure comes after one of them took its part, the text says what
            // was saved and the shown lists refresh
            let partial = |why: &str, fav: usize, hist: usize, loc: usize| TransferDone {
                text: if hist == 0 {
                    format!("Import incomplete (+{fav} favorites, +{loc} local saved): {why}")
                } else {
                    format!("Import incomplete (+{fav} favorites, +{hist} history, +{loc} local merged): {why}")
                },
                error: true,
                imported: false,

                lists: true,
                local_added: false,
            };
            let stopped = |e: &dyn std::fmt::Display, fav: usize, hist: usize, loc: usize| {
                let why = redact_text(&e.to_string(), &secrets);
                if fav + hist + loc == 0 {
                    done(format!("Import failed: {}. Nothing was imported.", why.trim_end_matches('.')), true, false)
                } else {
                    partial(&why, fav, hist, loc)
                }
            };
            for _attempt in 0..5 {
                let pb = match bookmarks.prepare_import(&imp.favorites, &imp.history) {
                    Ok(p) => p,
                    Err(e) => return stopped(&e, fav_added, hist_added, loc_added),
                };
                let pl = match local.prepare_many(&imp.stations) {
                    Ok(p) => p,
                    Err(e) => return stopped(&e, fav_added, hist_added, loc_added),
                };
                // nothing is saved unless every list that has something to take can be written
                if pb.changed {
                    if let Err(e) = bookmarks.check_writable() {
                        return stopped(&e, fav_added, hist_added, loc_added);
                    }
                }
                if pl.added > 0 {
                    if let Err(e) = local.check_writable() {
                        return stopped(&e, fav_added, hist_added, loc_added);
                    }
                }
                // a plan that went stale is made again; what an earlier round saved stays counted
                match bookmarks.apply_import_plan(&pb) {
                    Ok(true) => {
                        fav_added += pb.favorites_added;
                        hist_added += pb.history_added;
                    }
                    Ok(false) => continue,
                    Err(e) => return stopped(&e, fav_added, hist_added, loc_added),
                }
                match local.apply_many_plan(&pl) {
                    Ok(true) => {
                        loc_added += pl.added;
                        merged = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(e) => return stopped(&e, fav_added, hist_added, loc_added),
                }
            }
            if !merged {
                return if fav_added + hist_added + loc_added == 0 {
                    done("Import paused because Favorites or Local kept changing; please try again.".into(), true, false)
                } else {
                    partial("Favorites or Local kept changing; please try again.", fav_added, hist_added, loc_added)
                };
            }
            let history = if hist_added == 0 { String::new() } else { format!(", +{hist_added} history") };
            let settings_error = settings.restore(&imp.settings).err().map(|e| e.to_string());
            let flushed = files.flush(Duration::from_secs(5));
            let mut errs = ["bookmarks", "local", "settings"].into_iter()
                .filter(|name| files.has_failed_write(name))
                .map(|name| format!("{name}.json still needs to be saved"))
                .collect::<Vec<_>>();
            errs.extend(settings_error);
            if !errs.is_empty() {
                let first: Vec<String> = errs.iter().take(2).cloned().collect();
                return done(format!("Import merged (+{fav_added} favorites{history}, +{loc_added} local), but saving failed: {}", redact_text(&first.join("; "), &secrets)), true, true);
            }
            if !flushed {
                return done(format!("Import merged (+{fav_added} favorites{history}, +{loc_added} local); save is not confirmed yet."), false, true);
            }
            done(format!("Imported +{fav_added} favorites{history} and +{loc_added} local stations; settings saved."), false, true)
        });
    }

    /// Add station with several URLs (plan 8.1 step 6): at most 1,000, existing URLs skipped, never overwritten.
    pub fn add_local_batch(&mut self, urls: Vec<String>) {
        if self.batch_pending {
            return;
        }
        if urls.is_empty() || !urls.iter().all(|u| valid_url(u, true, false, false)) {
            self.set_status("\u{26a0} A stream URL was invalid; nothing was saved", true, None);
            return;
        }
        if urls.len() > 1000 {
            self.set_status("\u{26a0} A batch can contain at most 1,000 URLs; nothing was saved", true, None);
            return;
        }
        self.batch_pending = true;
        self.set_status(&format!("Preparing {} stream URLs for Local\u{2026}", n(urls.len())), false, None);
        let local = self.d.local.clone();
        let secrets = self.d.settings.secret_values();
        self.submit_io(TransferKind::Batch, move || {
            let rows = serde_json::Value::Array(urls.iter().map(|u| serde_json::json!({"title": redact_url(u), "url": u})).collect());
            let fail = |text: String| TransferDone { text, error: true, imported: false, lists: false, local_added: false };
            for attempt in 0..5 {
                let plan = match local.prepare_many(&rows) {
                    Ok(p) => p,
                    Err(e) => return fail(format!("\u{26a0} Could not prepare Local stations: {}", redact_text(&e.to_string(), &secrets))),
                };
                match local.apply_many_plan(&plan) {
                    Ok(true) => {
                        let text = match plan.added {
                            0 => "No new stations added; those stream URLs are already in Local".to_string(),
                            1 => "Added 1 station to Local".to_string(),
                            k => format!("Added {k} stations to Local"),
                        };
                        // Local is shown after any batch that ran, also one with nothing new (plan 5.6)
                        return TransferDone { text, error: false, imported: false, lists: false, local_added: true };
                    }
                    Ok(false) if attempt < 4 => continue,
                    Ok(false) => return fail("\u{26a0} Local stations changed repeatedly during this batch; nothing was saved. Try again.".into()),
                    Err(e) => return fail(format!("\u{26a0} Could not save to Local: {}", redact_text(&e.to_string(), &secrets))),
                }
            }
            fail("\u{26a0} Local stations changed repeatedly during this batch; nothing was saved. Try again.".into())
        });
    }

    pub(super) fn on_transfer(&mut self, kind: TransferKind, d: TransferDone) {
        self.transfer_pending -= 1;
        self.finish_transfer(kind);
        if d.local_added {
            self.show_local_after_add(&d.text);
            return;
        }
        if matches!(kind, TransferKind::Backup) {
            self.data_msg = d.text.clone();
        } else {
            self.set_status(&d.text, d.error, Some(5));
        }
        if d.imported {
            self.data_rev += 1;
            self.mem.clear();
            self.cat_mem.clear();
            self.cache_gen += 1;
        }
        if d.lists || d.imported {
            // Favorites and Local show their new contents
            let on_lists = matches!(self.view.current_service.as_deref(), Some(FAVORITES) | Some(LOCAL));
            if on_lists {
                if let Some(c) = self.view.current_category.clone() {
                    self.select_category(&c);
                }
            }
        }
        if d.lists && !d.imported && !d.error {
            // the reload of the open list writes its own status within milliseconds: the result of a station-list
            // import stays in view for a few seconds
            self.hold_notice(&d.text);
        }
    }

    /// Bytes under `cache/` and `icons/` of the data folder (Options: Disk usage).
    pub fn disk_usage(&self) -> (u64, u64) {
        fn dir_bytes(p: &Path) -> u64 {
            std::fs::read_dir(p).map(|rd| rd.filter_map(Result::ok).filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()).unwrap_or(0)
        }
        let root = self.d.files.root();
        (dir_bytes(&root.join("cache")), dir_bytes(&root.join("icons")))
    }
}

//! The search box and the filtering it drives, and what the status line says about the stations left.

use super::{RootView, Scope};
use crate::controller::SearchScope;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::time::Duration;

impl RootView {
    /// The loaded-list filter waits 220 ms after the last keystroke.
    pub(super) fn schedule_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_seq += 1;
        let seq = self.filter_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(220)).await;
            let _ = this.update(cx, |this, cx| {
                if this.filter_seq == seq {
                    this.apply_filter(cx);
                }
            });
        })
        .detach();
    }

    /// Apply the typed text to the table now (Enter, the debounce firing, or switching back to the loaded list).
    pub(crate) fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_seq += 1;
        let text = self.search.read(cx).value().to_string();
        self.table.update(cx, |t, cx| t.set_filter(&text, cx));
        self.match_report = (!text.trim().is_empty()).then_some(MatchReport::Search);
        self.report_matches(cx);
        cx.notify();
    }

    /// Say how many stations the last search or field filter left. A long list is narrowed away from the screen: the
    /// counts are then read when the table says it has them (`TableEvent::Narrowed`).
    pub(crate) fn report_matches(&mut self, cx: &mut Context<Self>) {
        if self.table.read(cx).settling() {
            return;
        }
        let Some(report) = self.match_report else { return };
        let (shown, total) = self.table.read(cx).counts();
        if !has_counts(report, total) {
            return;
        }
        self.match_report = None;
        self.app.controller.set_status(&match_message(report, shown, total), false, None);
    }

    /// Enter or the Search button: a server scope asks the provider; the loaded-list scope already filters as you type.
    pub(crate) fn run_search(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        match self.search_scope {
            Scope::Loaded => self.apply_filter(cx),
            Scope::ThisSource => {
                let supports = self.app.controller.view.current_service.as_deref().and_then(|c| self.app.controller.deps().host.meta(c)).is_some_and(|m| m.has_search);
                if text.trim().is_empty() {
                    self.app.controller.back_to_category();
                } else if supports {
                    self.app.controller.set_search(&text, SearchScope::ThisSource);
                } else {
                    self.app.controller.set_status("This service supports filtering its loaded list; choose Loaded list", false, Some(4));
                }
            }
            Scope::AllSources => self.app.controller.set_search(&text, SearchScope::AllSources),
        }
        cx.notify();
    }

    /// Switching to a server scope stops the debounce and clears the table filter without clearing the text;
    /// switching back re-applies the filter at once.
    pub(crate) fn set_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.search_scope = scope;
        self.filter_seq += 1;
        let ph = if scope == Scope::Loaded { "Filter loaded stations" } else { "Search stations\u{2026}" };
        self.search.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
        if scope == Scope::Loaded {
            self.apply_filter(cx);
        } else {
            self.table.update(cx, |t, cx| t.set_filter("", cx));
            self.match_report = None;
        }
        cx.notify();
    }

    /// Empty the search box and the table's filter with it (the box does not report a value set from here).
    pub(super) fn empty_search_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search.read(cx).value().is_empty() {
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.table.update(cx, |t, cx| t.set_filter("", cx));
        if self.match_report == Some(MatchReport::Search) {
            self.match_report = None;
        }
        self.filter_seq += 1;
    }

    /// Esc: empty the search box from anywhere in the window; the notice keeps its previous text.
    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.empty_search_box(window, cx);
        if self.search_scope != Scope::Loaded {
            self.app.controller.back_to_category();
        }
        cx.notify();
    }
}

/// Which narrowing the status line still has to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchReport {
    Search,
    Fields,
}

/// Field filters can be on before their feed's stations have arrived: nothing is said about an empty list.
fn has_counts(report: MatchReport, total: usize) -> bool {
    report != MatchReport::Fields || total > 0
}

fn match_message(report: MatchReport, shown: usize, total: usize) -> String {
    let (n, of) = (st_core::compat::thousands(shown as u64), st_core::compat::thousands(total as u64));
    match report {
        MatchReport::Search if shown == 0 => "No matches in this list \u{2014} clear the filter or search this source".to_string(),
        MatchReport::Search => format!("{n} of {of} stations"),
        MatchReport::Fields if shown == 0 => "No stations match the field filters \u{2014} right-click the feed, Fields\u{2026}, to change them".to_string(),
        MatchReport::Fields => format!("{n} of {of} stations match the field filters"),
    }
}


#[cfg(test)]
include!("search.tests.rs");

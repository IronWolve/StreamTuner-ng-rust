//! The Services sidebar's right-click menu (plan 4.6, 4.10).

use super::RootView;
use crate::controller::ListKind;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;
use st_host::OptionSpec;

type Me = Entity<RootView>;

fn entry(label: &str, me: &Me, f: impl Fn(&mut RootView, &mut Window, &mut Context<RootView>) + 'static) -> PopupMenuItem {
    let me = me.clone();
    PopupMenuItem::new(label.to_string()).on_click(move |_ev, window, cx| {
        me.update(cx, |this, cx| f(this, window, cx));
    })
}

fn export_entry(label: &str, kind: ListKind, me: &Me) -> PopupMenuItem {
    entry(label, me, move |t, _w, cx| {
        t.pick_save(kind.default_name(), cx, move |this, path, cx| {
            this.app.controller.export_list_csv(kind, path);
            cx.notify();
        })
    })
}

/// The menu for one service row.
pub(crate) fn service_menu(mut menu: PopupMenu, me: &Me, cid: &str, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let host = me.read(cx).app.controller.deps().host.clone();
    let settings = me.read(cx).app.controller.deps().settings.clone();
    let Some(meta) = host.meta(cid) else { return menu };
    if !meta.homepage.is_empty() {
        let url = meta.homepage.clone();
        menu = menu.item(entry("Open Website", me, move |t, _w, cx| {
            if st_core::security::valid_url(&url, false, true, false) {
                cx.open_url(&url);
            } else {
                t.app.controller.set_status("\u{26a0} Only HTTP(S) website links can be opened", true, Some(5));
            }
            cx.notify();
        }));
    }
    match cid {
        "bookmarks" => {
            menu = menu.separator().item(export_entry("Export Favorites\u{2026} (CSV)", ListKind::Favorites, me)).item(export_entry("Export History\u{2026} (CSV)", ListKind::History, me)).item(entry("Import to Favorites\u{2026} (CSV)", me, |t, _w, cx| {
                t.pick_file(cx, |this, path, cx| {
                    this.app.controller.import_favorites_csv(path);
                    cx.notify();
                })
            }));
        }
        "local" => menu = menu.separator().item(export_entry("Export list\u{2026} (CSV)", ListKind::Local, me)),
        _ => {}
    }
    if !meta.options_spec.is_empty() {
        menu = menu.separator();
        for spec in &meta.options_spec {
            match spec {
                OptionSpec::Choice { key, label, choices, default } => {
                    let current = settings.get_str(key, default);
                    let title = if label.is_empty() { "Quality".to_string() } else { label.clone() };
                    let (me2, key2, choices2) = (me.clone(), key.clone(), choices.clone());
                    menu = menu.submenu(title, window, cx, move |mut sub, _w, _cx| {
                        for (value, text) in &choices2 {
                            let (k, v, t) = (key2.clone(), value.clone(), text.clone());
                            let me3 = me2.clone();
                            sub = sub.item(
                                PopupMenuItem::new(text.clone()).checked(current == *value).on_click(move |_e, _w, cx| {
                                    let (k, v, t) = (k.clone(), v.clone(), t.clone());
                                    me3.update(cx, |this, cx| {
                                        let _ = this.app.controller.deps().settings.set(&k, Value::String(v));
                                        this.app.controller.set_status(&if t.is_empty() { "Saved".to_string() } else { format!("Selected: {t}") }, false, Some(3));
                                        cx.notify();
                                    });
                                }),
                            );
                        }
                        sub
                    });
                }
                OptionSpec::Secret { key, label } => {
                    let (k, l) = (key.clone(), label.clone());
                    menu = menu.item(entry(&format!("Set / change {label}\u{2026}"), me, move |t, w, cx| t.secret_dialog(k.clone(), l.clone(), w, cx)));
                }
            }
        }
    }
    let (cid_s, home) = (cid.to_string(), meta.homepage.clone());
    menu = menu.separator().item(entry("Fields\u{2026}", me, |t, w, cx| t.fields_dialog(w, cx))).item(entry("Options\u{2026}", me, |t, w, cx| t.options_dialog(w, cx)));
    if !home.is_empty() {
        menu = menu.item(entry("Refresh Icon", me, move |t, _w, cx| {
            t.icons.refresh_service(&cid_s, &home);
            cx.notify();
        }));
    }
    menu
}

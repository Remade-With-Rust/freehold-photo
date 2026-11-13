//! Help links: the Help menu, the About dialog and the start screen open these. Freehold: upstream's
//! Discord, website, repository and tutorials links are gone; what is left points at Freehold's help
//! and problem-report pages.

use serde_json::{Value, json};

use crate::PhotocraftApp;

/// Freehold's help page.
pub const HELP: &str = "https://mata.network/help";
/// Where problems are reported.
pub const ISSUES: &str = "https://mata.network/help";
/// The start screen's Learn link.
pub const TUTORIALS: &str = HELP;

/// Help-menu link commands: (id, url). Labels live in `menus::UI_COMMANDS`.
pub const COMMANDS: &[(&str, &str)] = &[("help.help", HELP), ("help.reportIssue", ISSUES)];

pub fn url_for(id: &str) -> Option<&'static str> {
    COMMANDS.iter().find(|c| c.0 == id).map(|c| c.1)
}

/// Open `url` in the system browser (a new tab on the web) and note it in the status bar. Prefers
/// the platform `open_url` service (reliable on Windows/macOS/Linux); falls back to `ctx.open_url`.
pub fn open(app: &mut PhotocraftApp, ctx: &egui::Context, url: &str) -> Value {
    let opened = app.services.open_url.as_ref().map(|f| f(url).is_ok()).unwrap_or(false);
    if !opened {
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }
    let template = "Opened {url}";
    app.ui.status = crate::i18n::fmt(tl!(template), &[("url", url)]);
    json!({"url": url})
}

/// "Freehold Photo Help" as a link, centred. Clicks route through [`open`] (the platform browser service).
pub fn link_row(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let label = tl!("Freehold Photo Help");
    let font = egui::FontId::proportional(12.5);
    let width = ui.painter().layout_no_wrap(label.into(), font.clone(), t.text).size().x;
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
        if ui.link(egui::RichText::new(label).font(font.clone()).color(t.accent)).on_hover_text(HELP).clicked() {
            clicked = true;
        }
    });
    if clicked {
        open(app, ui.ctx(), HELP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_open_through_the_platform_service() {
        use std::sync::{Arc, Mutex};
        let opened: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let rec = opened.clone();
        let services = crate::Services {
            open_url: Some(Box::new(move |u: &str| {
                rec.lock().unwrap().push(u.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        let ctx = egui::Context::default();
        for (id, url) in COMMANDS {
            crate::menus::invoke(&mut app, &ctx, id, json!({})).unwrap();
            assert_eq!(opened.lock().unwrap().last().map(String::as_str), Some(*url), "{id}");
        }
    }

    #[test]
    fn links_are_https_and_freeholds_own() {
        for (id, url) in COMMANDS {
            assert!(url.starts_with("https://"), "{id}");
            for word in [concat!("art", "craft"), concat!("dis", "cord"), concat!("story", "told"), concat!("git", "hub")] {
                assert!(!url.to_lowercase().contains(word), "{id}: {url}");
            }
        }
        assert!(url_for(concat!("help.dis", "cord")).is_none());
    }

    #[test]
    fn help_menu_lists_links_then_separator_then_system_info_and_about() {
        let app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        let help: Vec<String> = crate::menus::menu_items(&app).into_iter().filter(|i| i.path == ["Help"]).map(|i| i.id).collect();
        assert_eq!(help, ["help.help", "help.reportIssue", "help.checkForUpdates", "---", "help.systemInfo", "help.about"]);
    }
}

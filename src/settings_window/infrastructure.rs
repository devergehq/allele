//! Settings → Infrastructure: the global Traefik proxy and shared Docker
//! network, its status, and the folders it reads (DEV-1511 moves them onto
//! rows).

use gpui::*;

use super::row::{pane, spec_groups, switch, SettingRow, Source};
use super::search::SettingSpec;
use super::{push, SettingsWindowState};
use crate::theme::{theme, FONT_MONO};
use crate::{AppState, SettingsAction};

const PROXY: SettingSpec = SettingSpec {
    id: "base-infra",
    group: "Proxy",
    label: "Global Traefik proxy and shared network",
    help: "One Traefik reverse proxy and one 'allele' Docker network that every session \
           registers HTTPS routes against. Needs Docker. Allele runs only the proxy and \
           network; project services stay in your startup scripts.",
    key: Some("base_infra_enabled"),
    keywords: &[
        "infrastructure",
        "traefik",
        "proxy",
        "reverse proxy",
        "docker",
        "network",
        "https",
        "route",
        "port",
    ],
};
const ROUTES: SettingSpec = SettingSpec {
    id: "infra-routes",
    group: "Folders",
    label: "Dynamic routes",
    help: "Each session writes its routes here when it starts.",
    key: None,
    keywords: &["route", "dynamic", "traefik"],
};
const CERTS: SettingSpec = SettingSpec {
    id: "infra-certs",
    group: "Folders",
    label: "TLS certificates",
    help: "Drop *.pem files here. For local domains, point them at 127.0.0.1 with dnsmasq \
           and /etc/resolver (once, needs sudo).",
    key: None,
    keywords: &[
        "tls",
        "certificate",
        "cert",
        "pem",
        "dns",
        "dnsmasq",
        "resolver",
    ],
};

/// Every Infrastructure row, in pane order (DEV-1513).
pub(super) const SETTINGS: &[SettingSpec] = &[PROXY, ROUTES, CERTS];

/// Owns the mirrored base-infra toggle.
pub(super) struct InfraSection {
    enabled: bool,
}

impl InfraSection {
    pub(super) fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    fn set(
        &mut self,
        enabled: bool,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) {
        self.enabled = enabled;
        push(SettingsAction::UpdateBaseInfra(enabled), app, cx);
        cx.notify();
    }

    /// The row `id` names, built as the pane shows it.
    pub(super) fn setting(
        &self,
        id: &str,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> Option<SettingRow> {
        let row = match id {
            id if id == PROXY.id => {
                let enabled = self.enabled;
                let status = app
                    .upgrade()
                    .and_then(|app| app.read(cx).base_infra_status.clone());
                let mut row = SettingRow::of(&PROXY)
                    .control(switch(
                        "base-infra-toggle",
                        enabled,
                        cx.listener(move |this, _, _, cx| {
                            let app = this.app.clone();
                            this.infrastructure.set(!enabled, &app, cx);
                        }),
                    ))
                    .source(Source::of_bool(enabled, false))
                    .on_reset(cx.listener(|this, _, _, cx| {
                        let app = this.app.clone();
                        this.infrastructure.set(false, &app, cx);
                    }));
                if let Some(s) = status {
                    row = row.body(
                        div()
                            .text_size(px(11.0))
                            .text_color(status_color(&s))
                            .child(format!("Status: {s}")),
                    );
                }
                row
            }
            id if id == ROUTES.id => path_row(&ROUTES, crate::base_infra::dynamic_dir()),
            id if id == CERTS.id => path_row(&CERTS, crate::base_infra::certs_dir()),
            _ => return None,
        };
        Some(row)
    }

    pub(super) fn render(
        &self,
        app: &WeakEntity<AppState>,
        cx: &mut Context<SettingsWindowState>,
    ) -> impl IntoElement {
        let pane = pane(
            "infrastructure-pane",
            "Infrastructure",
            "HTTPS routes to your sessions' services through one shared proxy.",
            super::settings_file_link(cx),
        );
        spec_groups(pane, SETTINGS, |spec| self.setting(spec.id, app, cx))
    }
}

fn status_color(status: &str) -> Hsla {
    if status.contains("Running") {
        theme().success
    } else if status.contains("Starting")
        || status.contains("Stopping")
        || status.contains("Stopped")
    {
        theme().warning
    } else {
        theme().danger
    }
}

/// A folder Allele manages, shown under its row. A path has no break
/// opportunities, so it is clipped rather than left to widen the pane.
fn path_row(spec: &'static SettingSpec, path: Option<std::path::PathBuf>) -> SettingRow {
    let path = path
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    SettingRow::of(spec).body(
        div()
            .w_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .font_family(FONT_MONO)
            .text_size(px(11.0))
            .text_color(theme().text_secondary)
            .child(path),
    )
}

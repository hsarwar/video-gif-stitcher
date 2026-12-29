use super::icons::{self, Icon};
use eframe::egui::{self, Theme, ThemePreference};

pub(super) fn follow_system(ctx: &egui::Context) {
    ctx.set_theme(ThemePreference::System);
    // Some Linux window backends do not provide the desktop color preference.
    // Only update the fallback, so later native events and user choices win.
    if cfg!(target_os = "linux") && !cfg!(test) && ctx.system_theme().is_none() {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if let Some(theme) = linux_theme() {
                ctx.options_mut(|opts| opts.fallback_theme = theme);
                ctx.request_repaint();
            }
        });
    }
}

fn linux_theme() -> Option<Theme> {
    let read = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let portal = read(
        "gdbus",
        &[
            "call",
            "--session",
            "--timeout",
            "2",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.Read",
            "org.freedesktop.appearance",
            "color-scheme",
        ],
    );
    portal.as_deref().and_then(parse_preference).or_else(|| {
        read(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
        )
        .as_deref()
        .and_then(parse_preference)
    })
}

fn parse_preference(raw: &str) -> Option<Theme> {
    let value = raw
        .trim()
        .trim_matches(|c| matches!(c, '(' | ')' | ',' | '<' | '>' | '\''));
    match value {
        "uint32 1" | "prefer-dark" => Some(Theme::Dark),
        "uint32 2" | "prefer-light" => Some(Theme::Light),
        _ => None,
    }
}

pub(super) fn choose(ctx: &egui::Context, mode: ThemePreference) {
    if mode == ThemePreference::System {
        follow_system(ctx);
    } else {
        ctx.set_theme(mode);
    }
}

pub(super) fn menu(ui: &mut egui::Ui, ctx: &egui::Context) {
    let icon = if ctx.theme() == Theme::Dark {
        Icon::Moon
    } else {
        Icon::Sun
    };
    let response = icons::button(ui, true, icon, "Appearance");
    egui::Popup::from_toggle_button_response(&response).show(|ui| {
        let current = ctx.options(|o| o.theme_preference);
        ui.vertical(|ui| {
            for (mode, label) in [
                (ThemePreference::System, "Follow system"),
                (ThemePreference::Light, "Light"),
                (ThemePreference::Dark, "Dark"),
            ] {
                if ui.selectable_label(current == mode, label).clicked() {
                    choose(ctx, mode);
                    ui.close();
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_and_manual_themes() {
        assert_eq!(parse_preference("(<<uint32 1>>,)\n"), Some(Theme::Dark));
        assert_eq!(parse_preference("(<uint32 2>,)"), Some(Theme::Light));
        assert_eq!(parse_preference("'prefer-dark'\n"), Some(Theme::Dark));
        assert_eq!(parse_preference("(<uint32 0>,)"), None);
        let ctx = egui::Context::default();
        let report = |theme| {
            ctx.run_ui(
                egui::RawInput {
                    system_theme: Some(theme),
                    ..Default::default()
                },
                |_| {},
            )
            .textures_delta
            .clear();
        };
        follow_system(&ctx);
        report(Theme::Light);
        assert_eq!(ctx.theme(), Theme::Light);
        report(Theme::Dark);
        assert_eq!(ctx.theme(), Theme::Dark);
        ctx.set_theme(Theme::Light);
        report(Theme::Dark);
        assert_eq!(ctx.theme(), Theme::Light);
        follow_system(&ctx);
        assert_eq!(ctx.theme(), Theme::Dark);
    }
}

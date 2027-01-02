//! Restore window geometry and follow desktop theme and focus changes.
use super::{Keyboard, Preferences, SettingsWindow, State};
use crate::paths::{self, AppPaths};
use anyhow::Result;
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use std::fs;

// These IDs are persisted independently of the order of the navigation tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum Page {
    General = 0,
    Input = 1,
    Dictionaries = 3,
    Apps = 4,
    Privacy = 5,
    About = 6,
}

impl From<i32> for Page {
    fn from(id: i32) -> Self {
        match id {
            1 | 2 => Self::Input, // Candidates used to be a separate page.
            3 => Self::Dictionaries,
            4 => Self::Apps,
            5 => Self::Privacy,
            6 => Self::About,
            _ => Self::General,
        }
    }
}

/// Local logical pixels keep the restored size independent of display scale.
/// Position and placement belong to the desktop compositor.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct WindowState {
    page: i32,
    width: u32,
    height: u32,
}

impl WindowState {
    pub(super) fn restore(paths: &AppPaths, window: &SettingsWindow) {
        let state = fs::read_to_string(paths.state_dir.join("window.toml"))
            .ok()
            .and_then(|s| toml::from_str::<Self>(&s).ok());
        let page = if let Some(saved) = state {
            if (680..=8192).contains(&saved.width) && (480..=8192).contains(&saved.height) {
                window.window().set_size(slint::LogicalSize::new(
                    saved.width as f32,
                    saved.height as f32,
                ));
            }
            saved.page
        } else {
            fs::read_to_string(paths.state_dir.join("page"))
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        };
        window.global::<State>().set_page(Page::from(page) as i32);
    }

    // The current monitor becomes available after the window is mapped.
    // Constrain restored sizes once, then leave placement and resizing to the user.
    fn fit_display(window: &slint::Window) {
        let Some(screen) = window
            .with_winit_window(|win| win.current_monitor())
            .flatten()
        else {
            return;
        };
        let scale = window.scale_factor();
        let size = window.size().to_logical(scale);
        let display = screen.size().to_logical::<f32>(f64::from(scale));
        let width = size.width.min(display.width).max(680.);
        let height = size.height.min(display.height - 40.).max(480.);
        if width < size.width || height < size.height {
            window.set_size(slint::LogicalSize::new(width, height));
        }
    }

    pub(super) fn save(paths: &AppPaths, window: &SettingsWindow) -> Result<()> {
        let win = window.window();
        let size = win.size().to_logical(win.scale_factor());
        let state = Self {
            page: Page::from(window.global::<State>().get_page()) as i32,
            width: size.width.round() as u32,
            height: size.height.round() as u32,
        };
        paths::create_dir(&paths.state_dir)?;
        paths::atomic_write(
            &paths.state_dir.join("window.toml"),
            toml::to_string(&state)?.as_bytes(),
            true,
        )
    }
}

pub(super) fn install(window: &SettingsWindow) {
    use slint::winit_030::{
        EventResult,
        winit::{
            event::WindowEvent,
            keyboard::{Key, ModifiersState, NamedKey},
            window::Theme,
        },
    };
    let theme_window = window.as_weak();
    let mut first_frame = true;
    let mut modifiers = ModifiersState::empty();
    window.window().on_winit_window_event(move |window, event| {
        if first_frame && matches!(event, WindowEvent::RedrawRequested) {
            first_frame = false;
            WindowState::fit_display(window);
        }
        if let Some(w) = theme_window.upgrade() {
            match event {
                WindowEvent::ModifiersChanged(m) => modifiers = m.state(),
                WindowEvent::Focused(false) => modifiers = ModifiersState::empty(),
                WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => match event
                    .logical_key
                    .as_ref()
                {
                    Key::Character(c)
                        if modifiers == ModifiersState::CONTROL
                            && c.eq_ignore_ascii_case("f")
                            && !w.global::<Keyboard>().get_recording() =>
                    {
                        if !event.repeat {
                            w.invoke_open_search();
                        }
                        return EventResult::PreventDefault;
                    }
                    Key::Named(key) if w.get_search_open() => {
                        match key {
                            NamedKey::Escape => w.set_search_open(false),
                            NamedKey::ArrowUp => w.invoke_change_result(-1),
                            NamedKey::ArrowDown => w.invoke_change_result(1),
                            NamedKey::Tab => {
                                w.invoke_change_result(if modifiers.shift_key() { -1 } else { 1 })
                            }
                            _ => return EventResult::Propagate,
                        }
                        return EventResult::PreventDefault;
                    }
                    _ => {}
                },
                _ => {}
            }
            let theme = match event {
                WindowEvent::ThemeChanged(theme) => Some(*theme),
                WindowEvent::Focused(true) => {
                    let state = w.global::<State>();
                    state.invoke_action("check-source".into());
                    match Page::from(state.get_page()) {
                        Page::Input => state.invoke_request_candidate_style(false),
                        Page::Apps => w.global::<Preferences>().invoke_load_apps(),
                        _ => {}
                    }
                    w.window().with_winit_window(|win| win.theme()).flatten()
                }
                _ => None,
            };
            if let Some(t) = theme {
                w.global::<State>().set_system_dark(t == Theme::Dark);
            }
        }
        EventResult::Propagate
    });
    let close_window = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(w) = close_window.upgrade() {
            w.global::<State>().invoke_action("close".into());
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn saved_pages_keep_their_ids_after_merging_candidates_into_input() {
        for id in [0, 1, 3, 4, 5, 6] {
            assert_eq!(Page::from(id) as i32, id);
        }
        assert_eq!(Page::from(2), Page::Input);
        for id in [-1, 7, i32::MAX] {
            assert_eq!(Page::from(id), Page::General);
        }
    }
}

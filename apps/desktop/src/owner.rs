//! The service outlives the window. Only a hidden, idle owner may release
//! its WebView. A later activation invalidates the previous hide ticket.
use super::{Failure, Host, Theme};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{Monitor, PhysicalPosition, PhysicalSize, WebviewWindow};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Page {
    Write,
    Agents,
    Models,
    Review,
    Device,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Filter {
    Pending,
    Current,
    Evidence,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Privacy {
    Normal,
    Private,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    privacy: Privacy,
    at: String,
}

/// No draft text, search terms, log paths, model settings or grants.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    page: Page,
    theme: Theme,
    selected: Host,
    privacy: Privacy,
    filter: Filter,
    notes: Vec<Receipt>,
}

impl View {
    fn valid(&self) -> bool {
        self.notes.len() <= 5
            && self.notes.iter().all(|note| {
                (1..=96).contains(&note.id.len())
                    && note
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
                    && (1..=8).contains(&note.at.len())
                    && note.at.bytes().all(|b| b.is_ascii_digit() || b == b':')
            })
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Loading,
    Visible,
    Hidden(u32),
    Destroying,
    Absent,
    Exiting,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Show,
    AskQuit,
    Create,
    Exit,
}

#[derive(Clone, PartialEq)]
struct WorkArea {
    name: Option<String>,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
}

impl From<&Monitor> for WorkArea {
    fn from(display: &Monitor) -> Self {
        Self {
            name: display.name().cloned(),
            position: display.work_area().position,
            size: display.work_area().size,
            scale: display.scale_factor(),
        }
    }
}

pub const DEFAULT_SIZE: tauri::LogicalSize<f64> = tauri::LogicalSize::new(1000., 700.);

pub enum Initial {
    Window(tauri::LogicalPosition<f64>, tauri::LogicalSize<f64>),
    Maximized(tauri::LogicalPosition<f64>),
}

#[derive(Clone)]
pub struct Placement {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    monitor: WorkArea,
    maximized: bool,
}

impl Placement {
    // Tao converts logical builder coordinates against each display.
    // Mixed scaling can select the wrong monitor. In that case retain
    // the post-build physical restore, out of sight of the user.
    fn initial(&self, screens: &[WorkArea]) -> Option<Initial> {
        let monitor = &self.monitor;
        if !screens.contains(monitor)
            || screens.iter().any(|display| display.scale != monitor.scale)
        {
            return None;
        }
        if self.maximized {
            // The maximized frame can start outside the work area. Use
            // a normal-size restore rectangle on the same screen. Inset
            // by at least one unit to avoid a shared monitor edge.
            let mut anchor = monitor.position.to_logical::<f64>(monitor.scale);
            let size = monitor.size.to_logical::<f64>(monitor.scale);
            anchor.x += ((size.width - DEFAULT_SIZE.width) / 2.).max(1.);
            anchor.y += ((size.height - DEFAULT_SIZE.height) / 2.).max(1.);
            return Some(Initial::Maximized(anchor));
        }
        let x = self.position.x.checked_sub(monitor.position.x)?;
        let y = self.position.y.checked_sub(monitor.position.y)?;
        if !(0..i64::from(monitor.size.width)).contains(&i64::from(x))
            || !(0..i64::from(monitor.size.height)).contains(&i64::from(y))
        {
            return None;
        }
        Some(Initial::Window(
            self.position.to_logical(monitor.scale),
            self.size.to_logical(monitor.scale),
        ))
    }

    pub fn prepare(&self, app: &tauri::AppHandle) -> Option<Initial> {
        let displays = app.available_monitors().ok()?;
        self.initial(&displays.iter().map(WorkArea::from).collect::<Vec<_>>())
    }

    pub fn capture(window: &WebviewWindow) -> Option<Self> {
        if window.is_minimized().ok()? {
            return None;
        }
        Some(Self {
            position: window.outer_position().ok()?,
            size: window.inner_size().ok()?,
            monitor: WorkArea::from(&window.current_monitor().ok()??),
            maximized: window.is_maximized().ok()?,
        })
    }

    pub fn restore(self, window: &WebviewWindow) {
        // A laptop can wake without its earlier display. Keep the centered
        // default when the work area or DPI has changed.
        let matches = window.available_monitors().is_ok_and(|displays| {
            displays
                .iter()
                .any(|display| WorkArea::from(display) == self.monitor)
        });
        if matches {
            let _ = window.set_position(self.position);
            if self.maximized {
                let _ = window.maximize();
            } else {
                let _ = window.set_size(self.size);
            }
        }
    }
}

#[derive(Default)]
pub struct Cycle {
    phase: Phase,
    ticket: u32,
    attached: bool,
    reopen: bool,
    view: Option<View>,
    pub placement: Option<Placement>,
}

pub type Owner = Mutex<Cycle>;

impl Cycle {
    // Keep the snapshot until the restored page acknowledges it with Start.
    // A lost Ready response must not reset a private editor to normal.
    pub fn ready(&self) -> Result<(Option<&View>, Option<u32>), Failure> {
        let hidden = match self.phase {
            Phase::Hidden(id) => Some(id),
            Phase::Loading | Phase::Visible => None,
            _ => return Err("invalid_request"),
        };
        Ok((self.view.as_ref(), hidden))
    }

    pub fn attach(&mut self) -> Result<(), Failure> {
        match self.phase {
            Phase::Loading => self.phase = Phase::Visible,
            Phase::Visible | Phase::Hidden(_) => {}
            _ => return Err("invalid_request"),
        }
        self.attached = true;
        self.view = None;
        Ok(())
    }

    pub fn hide(&mut self) -> Option<u32> {
        if !matches!(self.phase, Phase::Visible | Phase::Loading) {
            return None;
        }
        self.ticket = self.ticket.wrapping_add(1);
        self.phase = Phase::Hidden(self.ticket);
        Some(self.ticket)
    }

    pub fn release(&mut self, ticket: u32, view: View) -> bool {
        if !self.attached || self.phase != Phase::Hidden(ticket) || !view.valid() {
            return false;
        }
        self.view = Some(view);
        self.phase = Phase::Destroying;
        true
    }

    pub fn activate(&mut self, quit: bool) -> Effect {
        match self.phase {
            Phase::Exiting => Effect::None,
            // No editable page exists before Start or after an idle handoff.
            _ if quit && (!self.attached || self.phase == Phase::Destroying) => {
                self.phase = Phase::Exiting;
                Effect::Exit
            }
            Phase::Hidden(_) | Phase::Visible => {
                self.phase = Phase::Visible;
                if quit { Effect::AskQuit } else { Effect::Show }
            }
            Phase::Destroying => {
                self.reopen = true;
                Effect::None
            }
            Phase::Absent => {
                self.phase = Phase::Loading;
                Effect::Create
            }
            Phase::Loading => Effect::None,
        }
    }

    pub fn destroyed(&mut self) -> Effect {
        if self.phase == Phase::Exiting {
            return Effect::None;
        }
        self.phase = Phase::Absent;
        self.attached = false;
        if std::mem::take(&mut self.reopen) {
            return self.activate(false);
        }
        Effect::None
    }

    pub fn destroy_failed(&mut self) -> Effect {
        if self.phase != Phase::Destroying {
            return Effect::None;
        }
        self.view = None;
        self.phase = Phase::Hidden(self.ticket);
        if std::mem::take(&mut self.reopen) {
            return self.activate(false);
        }
        Effect::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot() -> View {
        serde_json::from_value(json!({
            "page":"write","privacy":"private","theme":"light","selected":"dsh",
            "filter":"current","notes":[{"id":"a0123abcd","privacy":"private","at":"02:34"}]
        }))
        .unwrap()
    }

    #[test]
    fn initial_window_preserves_physical_bounds_and_rejects_ambiguous_displays() {
        let primary = WorkArea {
            name: Some("display".into()),
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(1920, 1040),
            scale: 1.25,
        };
        let secondary = WorkArea {
            name: Some("second".into()),
            position: PhysicalPosition::new(-1920, 0),
            ..primary.clone()
        };
        let mut old = Placement {
            position: PhysicalPosition::new(-1603, 70),
            size: PhysicalSize::new(1201, 850),
            monitor: secondary.clone(),
            maximized: false,
        };
        let screens = [primary.clone(), secondary.clone()];
        let Some(Initial::Window(position, size)) = old.initial(&screens) else {
            panic!("missing initial placement")
        };
        assert_eq!(position.to_physical::<i32>(secondary.scale), old.position);
        assert_eq!(size.to_physical::<u32>(secondary.scale), old.size);
        assert!(old.initial(std::slice::from_ref(&primary)).is_none());
        assert!(
            old.initial(&[
                WorkArea {
                    scale: 1.5,
                    ..primary.clone()
                },
                secondary.clone()
            ])
            .is_none()
        );
        assert!(
            old.initial(&[WorkArea {
                size: PhysicalSize::new(1920, 1000),
                ..secondary.clone()
            }])
            .is_none()
        );
        old.position.x = -1960;
        assert!(old.initial(&screens).is_none());
        old.maximized = true;
        let Some(Initial::Maximized(pos)) = old.initial(&screens) else {
            panic!("lost monitor")
        };
        assert!(pos.x < 0. && pos.x > -1920. / secondary.scale && pos.y > 0.);
        assert!(matches!(
            old.initial(&[secondary]),
            Some(Initial::Maximized(_))
        ));
    }

    #[test]
    fn a_late_ack_cannot_close_a_visible_or_newly_hidden_window() {
        let mut state = Cycle::default();
        state.attach().unwrap();
        let first = state.hide().unwrap();
        assert_eq!(state.activate(false), Effect::Show);
        assert!(!state.release(first, snapshot()));
        let next = state.hide().unwrap();
        assert!(!state.release(first, snapshot()));
        assert!(state.release(next, snapshot()));
        assert!(!state.release(next, snapshot()));
    }

    #[test]
    fn rapid_activation_builds_once_and_restores_the_session_once() {
        let mut state = Cycle::default();
        let early = state.hide().unwrap();
        assert_eq!(state.ready().unwrap().1, Some(early));
        assert!(!state.release(early, snapshot()));
        state.attach().unwrap();
        assert!(state.release(early, snapshot()));
        for _ in 0..3 {
            assert_eq!(state.activate(false), Effect::None);
        }
        assert_eq!(state.destroyed(), Effect::Create);
        assert_eq!(state.activate(false), Effect::None);
        let view = state.ready().unwrap().0.unwrap();
        assert!(matches!(view.privacy, Privacy::Private));
        assert_eq!(view.notes.len(), 1);
        assert!(matches!(
            state.ready().unwrap().0.unwrap().privacy,
            Privacy::Private
        ));
        state.attach().unwrap();
        assert!(state.ready().unwrap().0.is_none());
    }

    #[test]
    fn explicit_quit_never_recreates_an_absent_owner_or_skips_a_live_draft() {
        let mut state = Cycle::default();
        state.attach().unwrap();
        state.hide();
        assert_eq!(state.activate(true), Effect::AskQuit);
        let id = state.hide().unwrap();
        assert!(state.release(id, snapshot()));
        state.destroyed();
        assert_eq!(state.activate(true), Effect::Exit);
        assert_eq!(state.activate(false), Effect::None);
        assert_eq!(state.destroyed(), Effect::None);
    }

    #[test]
    fn failed_release_recovers_a_waiting_show_and_rejects_unexpected_fields() {
        let mut state = Cycle::default();
        state.attach().unwrap();
        let id = state.hide().unwrap();
        let mut view = snapshot();
        view.notes[0].id = "raw content".into();
        assert!(!state.release(id, view));
        let mut data = serde_json::to_value(snapshot()).unwrap();
        data["text"] = json!("private draft");
        assert!(serde_json::from_value::<View>(data).is_err());
        assert!(state.release(id, snapshot()));
        state.activate(false);
        assert_eq!(state.destroy_failed(), Effect::Show);
        assert!(state.ready().unwrap().0.is_none());
    }

    #[test]
    fn quit_during_startup_needs_no_pending_page_listener() {
        let mut state = Cycle::default();
        state.hide();
        assert_eq!(state.activate(true), Effect::Exit);
        assert!(state.attach().is_err());
        assert_eq!(state.activate(false), Effect::None);
    }
}

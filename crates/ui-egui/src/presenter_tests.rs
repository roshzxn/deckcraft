//! JJ3: `show.presenter` answers the setting and where presenter view appears.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;

use crate::Services;
use crate::test_harness::{harness, harness_with};
use craft::behavior::{Monitor, MonitorKey};
use craft::window::system::FakeSystem;
use deckcraft_engine::Session;
use std::sync::Arc;

#[test]
fn show_presenter_answers_on_and_window() {
    let mut h = harness(Session::with_new(), Services::default());
    let app = h.state_mut();
    let v = app.run("show.presenter", json!({"on": true})).unwrap();
    assert_eq!(v, json!({"on": true, "window": true}));
    let v = app.run("show.presenter", json!({})).unwrap();
    assert_eq!(v["on"], false, "no `on` toggles: {v}");
}

#[test]
fn presenter_view_needs_a_second_display() {
    // One display: the presenter window covered the show (or the show covered it) and the
    // hidden window stalled every frame.
    let presenter = |displays: Option<usize>, setting: bool| {
        let system = Arc::new(FakeSystem::default());
        system.set_monitors(
            (0..displays.unwrap_or(0))
                .map(|i| Monitor::new(MonitorKey::new(format!("Display {i}"), [1280, 800]), [i as i32 * 1280, 0], [1280, 800], 1.0))
                .collect(),
        );
        let mut h = harness_with(
            Session::with_new(),
            Services::default(),
            egui_kittest::Harness::builder().with_size(egui::vec2(1440.0, 900.0)),
            move |platform| platform.install.window_system = system,
        );
        h.state_mut().ui.presenter_view = setting;
        h.state_mut().start_show(0, false);
        h.run_steps(3);
        h.state().show.as_ref().map(|s| s.presenter)
    };
    assert_eq!(presenter(Some(1), true), Some(false));
    assert_eq!(presenter(Some(2), true), Some(true));
    assert_eq!(presenter(None, true), Some(true), "a host that can't count displays keeps Presenter View");
    assert_eq!(presenter(Some(2), false), Some(false), "the setting still turns it off");
}

#[test]
fn show_start_presenter_true_forces_presenter_view() {
    let mut h = harness(Session::with_new(), Services::default());
    let system = Arc::new(FakeSystem::default());
    system.set_monitors(vec![Monitor::new(MonitorKey::new("eDP-1".to_string(), [1920, 1080]), [0, 0], [1920, 1080], 1.0)]);
    let mut h2 = harness_with(
        Session::with_new(),
        Services::default(),
        egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 800.0)),
        move |platform| platform.install.window_system = system,
    );
    h.state_mut().run("show.start", json!({"from": 0, "presenter": true})).unwrap();
    h2.state_mut().run("show.start", json!({"from": 0, "presenter": true})).unwrap();
    h2.run_steps(2);
    assert_eq!(h2.state().show.as_ref().map(|s| s.presenter), Some(true));
}

#[test]
fn show_page_kind_waits_for_routing_to_settle() {
    let session = Session::with_new();
    let doc = session.active().unwrap().doc.clone();
    let mut show = crate::show::Show::new(&doc, 0, false, true);
    let primary = crate::monitors::MonitorInfo { name: "eDP-1".into(), primary: true, x: 0, y: 0, width: 1920, height: 1080, scale: 1.0 };
    show.routing = Some(crate::show::RoutingState { target: primary, generation: 1, started_at: 0.0, move_sent: true, settled: false });
    assert_eq!(show.page_kind(&doc, false), craft::ui::shell::PageKind::Window);
    show.routing.as_mut().unwrap().settled = true;
    assert_eq!(show.page_kind(&doc, false), craft::ui::shell::PageKind::Presentation);
}

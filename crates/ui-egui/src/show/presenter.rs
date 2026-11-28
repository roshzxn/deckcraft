use super::keys::keyboard;
use super::render::{fit, next_rect, render_thumb};
use super::zoom::{Zoom, grid_indices, paint_grid, see_all_hit, slide_aspect, toggle_blank, unit_uv, zoom_frame};
use super::{Align2, Color32, CornerRadius, Presentation, Rect, RenderOpts, Sense, Show, Stroke, Ui, pos2, theme, vec2};

pub(super) const NOTES_DEFAULT: f32 = 18.0;

pub(super) const NOTES_MIN: f32 = 12.0;

pub(super) const NOTES_MAX: f32 = 48.0;

pub(super) const NOTES_STEP: f32 = 4.0;

/// Presenter-view elapsed time. Pausing freezes the number; the show keeps playing.
#[derive(Clone, Copy)]
pub(super) struct PresenterTimer {
    origin: f64,
    frozen: f64,
    paused: bool,
}

impl PresenterTimer {
    pub(super) fn start(now: f64) -> Self {
        PresenterTimer { origin: finite_time(now), frozen: 0.0, paused: false }
    }

    pub(super) fn elapsed(self, now: f64) -> f64 {
        if self.paused {
            return finite_secs(self.frozen);
        }
        let dt = now - self.origin;
        finite_secs(self.frozen + if dt.is_finite() && dt > 0.0 { dt } else { 0.0 })
    }

    pub(super) fn paused(self) -> bool {
        self.paused
    }

    pub(super) fn toggle(&mut self, now: f64) {
        if self.paused {
            self.origin = finite_time(now);
            self.paused = false;
        } else {
            self.frozen = self.elapsed(now);
            self.paused = true;
        }
    }

    /// Zero the elapsed time. A paused timer stays paused at zero.
    pub(super) fn reset(&mut self, now: f64) {
        self.frozen = 0.0;
        self.origin = finite_time(now);
    }
}

fn finite_time(now: f64) -> f64 {
    if now.is_finite() { now } else { 0.0 }
}

fn finite_secs(n: f64) -> f64 {
    if n.is_finite() && n >= 0.0 { n } else { 0.0 }
}

pub(super) fn format_elapsed(secs: f64) -> String {
    let s = finite_secs(secs) as u64;
    let s = s.min(99 * 3600 + 59 * 60 + 59);
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Local wall clock for presenter view. `--:--` where there is no clock (wasm).
pub(super) fn wall_clock() -> String {
    match deckcraft_text::datetime::DateTime::now_local() {
        Some(t) if t.hour < 24 && t.minute < 60 => format!("{:02}:{:02}", t.hour, t.minute),
        _ => "--:--".to_string(),
    }
}

/// The Presenter View's preview of slide `n`, `size` pixels.
fn render_preview(doc: &Presentation, n: usize, size: (u32, u32), threads: u16) -> egui::ColorImage {
    let opts = RenderOpts { scale: size.0 as f64 / doc.slide_size.width.max(1.0), size: Some(size), threads, ..Default::default() };
    crate::textures::to_color_image(&deckcraft_render::render_slide(doc, n, &opts), false)
}

/// Render the presenter window and set `keep` false when the user ends or closes the show.
pub(super) fn presenter_window(ctx: &egui::Context, show: &mut Show, doc: &std::sync::Arc<Presentation>, now: f64, keep: &mut bool) {
    let cur = show.state.slide;
    let next = show.state.peek_next(doc);
    let cur_tex = show.tex.as_ref().map(|(_, t)| t.clone());
    // The preview wanted: slide `n` of this presentation (an edit replaces it).
    let is = |d: &std::sync::Arc<Presentation>, k: usize, n: usize| std::sync::Arc::ptr_eq(d, doc) && k == n;
    if let Some(n) = next
        && show.next_tex.as_ref().is_none_or(|(d, k, _)| !is(d, *k, n))
    {
        // A very tall slide shape would otherwise ask for a picture taller than the GPU's limit.
        let next_size = crate::textures::fit_size(
            (480, (480.0 * doc.slide_size.height / doc.slide_size.width.max(1.0)).clamp(1.0, 1e9) as u32),
            crate::textures::max_side(ctx),
        );
        // Rendered on another thread, so turning the page doesn't wait for the preview (#964). One
        // render at a time: paging faster than it renders asks for the newest preview once it is
        // done, and a finished one no longer wanted is dropped.
        if let Some((d, k, rx)) = show.next_job.take() {
            match rx.try_recv() {
                Ok(ci) if is(&d, k, n) => show.next_tex = Some((d, k, crate::textures::upload(ctx, "presenter-next", ci))),
                Ok(_) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => show.next_job = Some((d, k, rx)),
                // The worker died: render this one here, as before, rather than start another.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    show.next_tex = Some((doc.clone(), n, crate::textures::upload(ctx, "presenter-next", render_preview(doc, n, next_size, 0))));
                }
            }
        }
        if show.next_job.is_none() && show.next_tex.as_ref().is_none_or(|(d, k, _)| !is(d, *k, n)) {
            let (tx, rx) = std::sync::mpsc::channel();
            let worker_doc = doc.clone();
            // The web has no threads: render it here.
            let spawned = !cfg!(target_arch = "wasm32")
                && std::thread::Builder::new()
                    .name("show-next-preview".into())
                    .spawn(move || {
                        let _ = tx.send(render_preview(&worker_doc, n, next_size, 1));
                    })
                    .is_ok();
            if spawned {
                #[cfg(test)]
                {
                    show.preview_spawns += 1;
                }
                show.next_job = Some((doc.clone(), n, rx));
            } else {
                show.next_tex = Some((doc.clone(), n, crate::textures::upload(ctx, "presenter-next", render_preview(doc, n, next_size, 0))));
            }
        }
        if show.next_job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
    let next_tex = show.next_tex.as_ref().filter(|(d, k, _)| next.is_some_and(|n| is(d, *k, n))).map(|(_, _, t)| t.clone());
    let no_notes = deckcraft_model::text::TextBody::default();
    let notes = doc.slides.get(cur).map_or(&no_notes, |s| &s.notes);
    let clock = wall_clock();
    // The presenter clock only moves when this window is drawn again.
    ctx.request_repaint_after(std::time::Duration::from_millis(500));
    let mut actions = vec![];
    // The presenter window is dark; default buttons draw dark text on it (#221).
    let button = |ui: &mut Ui, s: &str| {
        ui.add(egui::Button::new(egui::RichText::new(s).size(15.0).color(Color32::WHITE)).fill(Color32::from_gray(60)).min_size(vec2(0.0, 30.0)))
    };
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("deckcraft_presenter"),
        egui::ViewportBuilder::default().with_title("Presenter View — DeckCraft").with_inner_size([1100.0, 700.0]),
        |ui, _| {
            if !keyboard(ui.ctx(), show, doc, now, true) {
                *keep = false;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            let elapsed = show.timer.elapsed(now);
            let paused = show.timer.paused();
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::from_gray(24)).inner_margin(egui::Margin::same(16))).show(ui, |ui| {
                if let Some((msg, until)) = &show.hud_toast {
                    if now < *until {
                        ui.horizontal(|ui| {
                            egui::Frame::NONE
                                .fill(Color32::from_rgb(30, 100, 180))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(egui::Margin::symmetric(12, 6))
                                .show(ui, |ui| {
                                    ui.label(egui::RichText::new(msg).color(Color32::WHITE).strong());
                                });
                        });
                        ui.add_space(6.0);
                    }
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format_elapsed(elapsed)).size(22.0).color(if paused {
                        Color32::from_gray(160)
                    } else {
                        Color32::WHITE
                    }));
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(clock.clone()).size(16.0).color(Color32::from_gray(200)));
                    ui.add_space(20.0);
                    ui.label(egui::RichText::new(format!("Slide {} of {}", cur + 1, doc.slides.len())).size(16.0).color(Color32::from_gray(200)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "End Show").clicked() {
                            *keep = false;
                        }
                        if button(ui, "Next ▶").clicked() {
                            actions.push(show.state.next(doc));
                        }
                        if button(ui, "◀ Previous").clicked() {
                            actions.push(show.state.prev(doc));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if button(ui, if paused { "Resume" } else { "Pause" }).clicked() {
                        show.timer.toggle(now);
                    }
                    if button(ui, "Reset").clicked() {
                        show.timer.reset(now);
                    }
                    if button(ui, if show.blank == Some(Color32::BLACK) { "Black on" } else { "Black" }).clicked() {
                        toggle_blank(show, Color32::BLACK);
                    }
                    if button(ui, if show.blank == Some(Color32::WHITE) { "White on" } else { "White" }).clicked() {
                        toggle_blank(show, Color32::WHITE);
                    }
                    let audience_id = egui::ViewportId::ROOT;
                    let presenter_id = egui::ViewportId::from_hash_of("deckcraft_presenter");
                    if button(ui, "⇄ Swap (F6)").on_hover_text("Swap Slide Show and Presenter View monitors (F6 / Alt+S)").clicked() {
                        show.swapped = !show.swapped;
                        let choice = show.monitor_choice.as_deref().unwrap_or("auto");
                        let (aud_mon, pres_mon) = crate::monitors::get_active_routing(choice, show.swapped);
                        let (aud_pos, pres_pos) = crate::monitors::presentation_placement(choice, show.swapped);
                        ctx.send_viewport_cmd_to(audience_id, egui::ViewportCommand::OuterPosition(aud_pos));
                        ctx.send_viewport_cmd_to(presenter_id, egui::ViewportCommand::OuterPosition(pres_pos));
                        crate::monitors::route_presentation(choice, show.swapped);
                        show.hud_toast = Some((format!("Slide Show ➔ {} | Presenter View ➔ {}", aud_mon.name, pres_mon.name), now + 2.5));
                    }
                    let choice = show.monitor_choice.as_deref().unwrap_or("auto");
                    let (aud_mon, _) = crate::monitors::get_active_routing(choice, show.swapped);
                    let all_monitors = crate::monitors::detect_monitors();
                    let switcher_label = format!("🖥 Display: {}", aud_mon.name);
                    egui::ComboBox::from_id_salt("presenter_display_settings")
                        .selected_text(egui::RichText::new(switcher_label).size(14.0).color(Color32::WHITE))
                        .show_ui(ui, |ui| {
                            ui.label(egui::RichText::new("Slide Show Target:").strong().size(13.0));
                            for m in &all_monitors {
                                let label = crate::monitors::format_monitor_label(m);
                                let is_active = aud_mon.name == m.name;
                                if ui.selectable_label(is_active, &label).clicked() {
                                    show.monitor_choice = Some(m.name.clone());
                                    show.swapped = false;
                                    let (new_aud, new_pres) = crate::monitors::get_active_routing(&m.name, false);
                                    let (aud_pos, pres_pos) = crate::monitors::presentation_placement(&m.name, false);
                                    ctx.send_viewport_cmd_to(audience_id, egui::ViewportCommand::OuterPosition(aud_pos));
                                    ctx.send_viewport_cmd_to(presenter_id, egui::ViewportCommand::OuterPosition(pres_pos));
                                    crate::monitors::route_presentation(&m.name, false);
                                    show.hud_toast = Some((format!("Slide Show ➔ {} | Presenter View ➔ {}", new_aud.name, new_pres.name), now + 2.5));
                                }
                            }
                            ui.separator();
                            if ui.button("⇄ Swap Displays (F6)").clicked() {
                                show.swapped = !show.swapped;
                                let choice = show.monitor_choice.as_deref().unwrap_or("auto");
                                let (new_aud, new_pres) = crate::monitors::get_active_routing(choice, show.swapped);
                                let (aud_pos, pres_pos) = crate::monitors::presentation_placement(choice, show.swapped);
                                ctx.send_viewport_cmd_to(audience_id, egui::ViewportCommand::OuterPosition(aud_pos));
                                ctx.send_viewport_cmd_to(presenter_id, egui::ViewportCommand::OuterPosition(pres_pos));
                                crate::monitors::route_presentation(choice, show.swapped);
                                show.hud_toast = Some((format!("Slide Show ➔ {} | Presenter View ➔ {}", new_aud.name, new_pres.name), now + 2.5));
                            }
                        });
                    if button(ui, if show.presenter_grid { "All slides on" } else { "All slides" }).clicked() {
                        show.presenter_grid = !show.presenter_grid;
                    }
                    if button(ui, show.zoom_label()).clicked() {
                        show.zoom_key();
                    }
                    if button(ui, "End Show").clicked() {
                        *keep = false;
                    }
                });
                ui.add_space(8.0);
                let avail = ui.available_rect_before_wrap();
                if show.presenter_grid {
                    // The grid fills this window; the audience keeps seeing the current slide.
                    paint_grid(ui.painter(), ui.ctx(), show, doc, avail);
                    let hit = ui.interact(avail, ui.scope_id().with("presenter_grid"), Sense::click());
                    if hit.clicked()
                        && let Some(p) = hit.interact_pointer_pos()
                        && let Some(n) = see_all_hit(avail, grid_indices(doc.slides.len()).len(), slide_aspect(doc), p)
                        && let Some(&i) = grid_indices(doc.slides.len()).get(n)
                    {
                        show.presenter_grid = false;
                        show.blank = None;
                        show.zoom = None;
                        show.zoom_arm = false;
                        actions.push(show.state.goto(doc, i));
                    }
                    return;
                }
                let filmstrip_height = 120.0_f32;
                let filmstrip_rect = Rect::from_min_max(pos2(avail.min.x, (avail.max.y - filmstrip_height).max(avail.min.y)), avail.max);
                let upper_rect = Rect::from_min_max(avail.min, pos2(avail.max.x, (filmstrip_rect.min.y - 8.0).max(avail.min.y)));

                let left = Rect::from_min_max(upper_rect.min, pos2(upper_rect.min.x + upper_rect.width() * 0.60, upper_rect.max.y));
                let right = Rect::from_min_max(pos2(left.max.x + 16.0, upper_rect.min.y), upper_rect.max);
                let cr = fit(Rect::from_min_max(left.min, pos2(left.max.x, left.min.y + left.height() * 0.95)), doc);
                let cr = Rect::from_min_size(left.min, cr.size());
                if let Some(t) = &cur_tex {
                    ui.painter().image(t.id(), cr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                if let Some(z) = show.zoom {
                    let mark = zoom_frame(cr, z.uv());
                    ui.painter().rect_stroke(mark, CornerRadius::ZERO, Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Inside);
                }
                if show.zoom_arm {
                    let hit = ui.interact(cr, ui.scope_id().with("presenter_zoom"), Sense::click());
                    hit.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Zoom"));
                    if hit.clicked()
                        && let Some(p) = hit.interact_pointer_pos()
                        && cr.width() > 1.0
                        && cr.height() > 1.0
                    {
                        show.zoom = Some(Zoom::at((p.x - cr.min.x) / cr.width(), (p.y - cr.min.y) / cr.height()));
                        show.zoom_arm = false;
                    }
                }
                if let Some(c) = show.blank {
                    ui.painter().rect_filled(cr, CornerRadius::ZERO, c);
                }
                let nr = next_rect(right, doc);
                ui.painter().text(right.min, Align2::LEFT_TOP, "Next", theme::font(13.0), Color32::from_gray(170));
                match &next_tex {
                    Some(t) => {
                        ui.painter().image(t.id(), nr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    None => {
                        ui.painter().rect_filled(nr, CornerRadius::ZERO, Color32::from_gray(40));
                        // A next slide whose preview is still on its way is not the end.
                        if next.is_none() {
                            ui.painter().text(nr.center(), Align2::CENTER_CENTER, "End of slide show", theme::font(13.0), Color32::from_gray(170));
                        }
                    }
                }
                let notes_head = Rect::from_min_size(pos2(right.min.x, nr.max.y + 8.0), vec2(right.width(), 24.0));
                let mut head = ui.new_child(egui::UiBuilder::new().max_rect(notes_head));
                head.horizontal(|ui| {
                    ui.label(egui::RichText::new("Notes").size(13.0).color(Color32::from_gray(170)));
                    if ui.button("A-").clicked() {
                        show.nudge_notes(-NOTES_STEP);
                    }
                    ui.label(egui::RichText::new(format!("{}", show.notes_px as i32)).size(13.0).color(Color32::from_gray(200)));
                    if ui.button("A+").clicked() {
                        show.nudge_notes(NOTES_STEP);
                    }
                });
                let notes_rect = Rect::from_min_max(pos2(right.min.x, notes_head.max.y + 4.0), right.max);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(notes_rect));
                egui::ScrollArea::vertical().show(&mut child, |ui| {
                    presenter_notes(ui, notes, show.notes_px);
                });

                // Bottom Filmstrip of All Slides (click to display)
                let mut film_ui = ui.new_child(egui::UiBuilder::new().max_rect(filmstrip_rect));
                film_ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("ALL SLIDES (click to present):").size(12.0).color(Color32::from_gray(180)).strong());
                    ui.label(egui::RichText::new(format!("{} slides", doc.slides.len())).size(11.0).color(Color32::from_gray(130)));
                });
                film_ui.add_space(2.0);
                egui::ScrollArea::horizontal().id_salt("presenter_filmstrip").show(&mut film_ui, |ui| {
                    ui.horizontal(|ui| {
                        let aspect = (doc.slide_size.width / doc.slide_size.height.max(1.0)).clamp(0.5, 3.0) as f32;
                        let card_h = 68.0_f32;
                        let card_w = (card_h * aspect).clamp(55.0, 140.0);
                        for i in 0..doc.slides.len() {
                            let active = i == cur;
                            let (rect, resp) = ui.allocate_exact_size(vec2(card_w, card_h + 18.0), Sense::click());
                            let thumb_rect = Rect::from_min_size(rect.min, vec2(card_w, card_h));

                            let bg = if active { Color32::from_rgb(20, 50, 90) } else { Color32::from_gray(35) };
                            ui.painter().rect_filled(thumb_rect, CornerRadius::same(3), bg);

                            let tex = match show.thumbs.iter().find(|(k, _)| *k == i).map(|(_, t)| t.clone()) {
                                Some(t) => Some(t),
                                None => render_thumb(ui.ctx(), show, doc, i),
                            };
                            if let Some(t) = tex {
                                ui.painter().image(t.id(), thumb_rect, unit_uv(), Color32::WHITE);
                            }

                            let stroke_color = if active {
                                Color32::from_rgb(0, 160, 255)
                            } else if resp.hovered() {
                                Color32::from_gray(180)
                            } else {
                                Color32::from_gray(65)
                            };
                            let stroke_width = if active { 2.5 } else { 1.0 };
                            ui.painter().rect_stroke(
                                thumb_rect,
                                CornerRadius::same(3),
                                Stroke::new(stroke_width, stroke_color),
                                egui::StrokeKind::Inside,
                            );

                            let title = doc.slides.get(i).map(|s| s.title()).unwrap_or_default();
                            let label_text = if active {
                                format!("▶ {}. {}", i + 1, truncate_slide_title(&title, 12))
                            } else if !title.trim().is_empty() {
                                format!("{}. {}", i + 1, truncate_slide_title(&title, 14))
                            } else {
                                format!("Slide {}", i + 1)
                            };
                            let text_color = if active { Color32::from_rgb(0, 200, 255) } else { Color32::from_gray(200) };
                            ui.painter().text(
                                pos2(thumb_rect.center().x, thumb_rect.max.y + 9.0),
                                Align2::CENTER_CENTER,
                                label_text,
                                theme::font(11.0),
                                text_color,
                            );

                            if resp.clicked() {
                                actions.push(show.state.goto(doc, i));
                            }
                        }
                    });
                });
            });
            if ui.input(|i| i.viewport().close_requested()) {
                show.presenter = false;
                // A grid left open in the closed window would hold auto-advance for the rest of the show.
                show.presenter_grid = false;
            }
        },
    );
    for a in actions {
        if !show.apply(a, doc, now) {
            *keep = false;
        }
    }
}

/// The current slide's notes in the presenter's notes pane, `px` for 12 pt text.
pub(super) fn presenter_notes(ui: &mut Ui, notes: &deckcraft_model::text::TextBody, px: f32) -> egui::Response {
    let color = Color32::from_gray(230);
    if notes.text().is_empty() {
        ui.label(egui::RichText::new("No notes.").size(px).color(color))
    } else {
        crate::notes::view(ui, notes, &crate::notes::Look { size: px, color: Some(color) })
    }
}

fn truncate_slide_title(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() > max_chars {
        let mut r: String = trimmed.chars().take(max_chars).collect();
        r.push('…');
        r
    } else {
        trimmed.to_string()
    }
}

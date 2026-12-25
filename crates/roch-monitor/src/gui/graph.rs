//! The graph panel: each selected sensor's history over the last few minutes, the way HWiNFO
//! opens a graph from a sensor row. Sensors sharing a unit share a chart; a temperature and a fan
//! speed never share an axis.

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};
use roch_sensors::model::format_value;

use super::theme::{self, Palette};

pub struct Series {
    pub key: String,
    pub label: String,
    pub unit: String,
    pub decimals: u8,
    pub color: Color32,
    pub points: Vec<(f32, f32)>,
    pub current: f64,
}

/// "-5:00" for 300 seconds back.
pub fn ago(seconds: f32) -> String {
    let s = seconds.round() as i64;
    if s == 0 { "now".into() } else { format!("-{}:{:02}", s / 60, s % 60) }
}

/// A y range that shows every point with a little air, and something sensible for a flat line.
pub fn y_range(values: impl Iterator<Item = f32>) -> Option<(f32, f32)> {
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for v in values.filter(|v| v.is_finite()) {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if !lo.is_finite() {
        return None;
    }
    let span = hi - lo;
    let pad = if span > 0.0 { span * 0.08 } else { (hi.abs() * 0.05).max(1.0) };
    Some((lo - pad, hi + pad))
}

/// Decimals for the value axis: the sensor's own, and more where its labels are closer together
/// than that, or a nearly flat line would read 5.7, 5.7, 5.6, 5.6 up the side.
fn axis_decimals(own: u8, step: f32) -> usize {
    let mut decimals = usize::from(own);
    while decimals < 4 && step > 0.0 && 10f32.powi(-(decimals as i32)) > step {
        decimals += 1;
    }
    decimals
}

/// Nearest reading to `target` within the visible window `[t0, ..]`, in O(log N) over sorted times.
/// Between two readings there is always one; before the first or after the last, only as far as the
/// readings there are apart, or `slack` seconds: further out nothing was measured.
fn nearest_in_window(points: &[(f32, f32)], t0: f32, target: f32, slack: f32) -> Option<f32> {
    let start = points.partition_point(|&(pt, _)| pt < t0);
    let slice = &points[start..];
    if slice.is_empty() {
        return None;
    }
    let idx = slice.partition_point(|&(pt, _)| pt < target);
    let best = match (idx.checked_sub(1).map(|i| slice[i]), slice.get(idx).copied()) {
        (Some(a), Some(b)) => {
            if (a.0 - target).abs() <= (b.0 - target).abs() {
                a
            } else {
                b
            }
        }
        (Some(a), None) => {
            let apart = idx.checked_sub(2).map_or(0.0, |i| a.0 - slice[i].0);
            if target - a.0 > apart.max(slack) {
                return None;
            }
            a
        }
        (None, Some(b)) => {
            let apart = slice.get(1).map_or(0.0, |next| next.0 - b.0);
            if b.0 - target > apart.max(slack) {
                return None;
            }
            b
        }
        (None, None) => return None,
    };
    Some(best.1)
}

/// Draw every chart into the space given. Returns the keys whose remove button was clicked.
pub fn draw(ui: &mut Ui, series: &[Series], now: f32, window: f32, p: &Palette) -> Vec<String> {
    // Time is divided by the window below; a zero one would put every point at infinity.
    let window = window.max(1.0);
    let mut removed = Vec::new();
    let mut units: Vec<&str> = Vec::new();
    for s in series {
        if !units.contains(&s.unit.as_str()) {
            units.push(&s.unit);
        }
    }
    if units.is_empty() {
        ui.label(
            egui::RichText::new("Click sensors to graph them; Ctrl+click adds without leaving the list.")
                .color(p.muted),
        );
        return removed;
    }
    // Take exactly the space that is left, once, and divide it by hand. Allocating chart by chart
    // added the item spacing on top of it, the panel grew to fit, and the next frame's charts were
    // sized from the bigger panel: it crept 4 px a frame until it filled the window.
    let area = ui.available_rect_before_wrap();
    ui.allocate_rect(area, Sense::hover());
    let gap = 8.0;
    let n = units.len() as f32;
    let each = ((area.height() - gap * (n - 1.0)) / n).max(40.0);
    for (u_index, unit) in units.iter().enumerate() {
        let top = area.top() + u_index as f32 * (each + gap);
        let rect = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), each));
        let members: Vec<&Series> = series.iter().filter(|s| s.unit == *unit).collect();
        removed.extend(chart(ui, rect, &members, now, window, p));
    }
    removed
}

fn chart(ui: &mut Ui, rect: Rect, members: &[&Series], now: f32, window: f32, p: &Palette) -> Vec<String> {
    let mut removed = Vec::new();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, egui::CornerRadius::same(4), p.panel);
    painter.rect_stroke(rect, egui::CornerRadius::same(4), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

    // Legend along the top, wrapping onto further lines: swatch, name, current value, remove button.
    const LINE: f32 = 18.0;
    let left = rect.left() + 8.0;
    let mut x = left;
    let mut legend_y = rect.top() + 11.0;
    for s in members {
        let text = format!("{}  {}", s.label, format_value(s.current, &s.unit, s.decimals));
        let galley = painter.layout_no_wrap(text, theme::regular(theme::body() - 1.0), p.text);
        let item = 12.0 + galley.size().x + 6.0 + 14.0 + 14.0;
        if x > left && x + item > rect.right() - 8.0 {
            x = left;
            legend_y += LINE;
        }
        painter.rect_filled(
            Rect::from_center_size(pos2(x + 4.0, legend_y), vec2(8.0, 8.0)),
            egui::CornerRadius::same(2),
            s.color,
        );
        x += 12.0;
        let width = galley.size().x;
        painter.galley(pos2(x, legend_y - galley.size().y / 2.0), galley, p.text);
        x += width + 6.0;
        let close = Rect::from_center_size(pos2(x + 5.0, legend_y), vec2(14.0, 14.0));
        let resp = ui.interact(close, ui.scope_id().with(("graph-remove", &s.key)), Sense::click());
        let color = if resp.hovered() { p.accent } else { p.muted };
        painter.text(close.center(), Align2::CENTER_CENTER, "×", theme::bold(theme::body()), color);
        if resp.clicked() {
            removed.push(s.key.clone());
        }
        resp.on_hover_text("Remove from the graph");
        x += 28.0;
    }

    let plot =
        Rect::from_min_max(pos2(rect.left() + 70.0, legend_y + 13.0), pos2(rect.right() - 12.0, rect.bottom() - 20.0));
    if plot.width() < 40.0 || plot.height() < 20.0 {
        return removed;
    }
    let t0 = now - window;
    let visible = members.iter().flat_map(|s| {
        let start = s.points.partition_point(|&(t, _)| t < t0);
        s.points[start..].iter().map(|(_, v)| *v)
    });
    let Some((lo, hi)) = y_range(visible) else {
        painter.text(plot.center(), Align2::CENTER_CENTER, "No readings yet", theme::regular(theme::body()), p.muted);
        return removed;
    };
    let to_screen = |t: f32, v: f32| -> Pos2 {
        pos2(plot.left() + (t - t0) / window * plot.width(), plot.bottom() - (v - lo) / (hi - lo) * plot.height())
    };

    // Grid: four bands up the value axis and along time; two up the axis on a short chart, where
    // five labels would sit on top of each other.
    let bands = if plot.height() < 90.0 { 2 } else { 4 };
    let decimals = axis_decimals(members.first().map_or(0, |s| s.decimals).min(2), (hi - lo) / bands as f32);
    for i in 0..=bands {
        let f = i as f32 / bands as f32;
        let y = plot.bottom() - f * plot.height();
        painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, p.grid));
        let v = lo + f * (hi - lo);
        // The unit rides on the top label, where it cannot collide with the legend.
        let label = if i == bands && !members[0].unit.is_empty() {
            format!("{v:.prec$} {}", members[0].unit, prec = decimals)
        } else {
            format!("{v:.prec$}", prec = decimals)
        };
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            label,
            theme::regular(theme::body() - 1.5),
            p.muted,
        );
        let tx = plot.left() + f * plot.width();
        painter.line_segment([pos2(tx, plot.top()), pos2(tx, plot.bottom())], Stroke::new(1.0, p.grid));
        painter.text(
            pos2(tx, plot.bottom() + 3.0),
            Align2::CENTER_TOP,
            ago(window * (1.0 - f)),
            theme::regular(theme::body() - 1.5),
            p.muted,
        );
    }

    // The lines, broken wherever a reading is missing rather than drawn through it.
    for s in members {
        let mut run: Vec<Pos2> = Vec::new();
        let flush = |run: &mut Vec<Pos2>| {
            if run.len() >= 2 {
                painter.add(Shape::line(std::mem::take(run), Stroke::new(1.6, s.color)));
            } else if run.len() == 1 {
                painter.circle_filled(run[0], 1.6, s.color);
                run.clear();
            }
        };
        let start = s.points.partition_point(|&(t, _)| t < t0);
        for &(t, v) in &s.points[start..] {
            if v.is_finite() {
                run.push(to_screen(t, v));
            } else {
                flush(&mut run);
            }
        }
        flush(&mut run);
    }

    // Hover: the time under the pointer and each series' value there.
    if let Some(at) = ui.ctx().pointer_hover_pos().filter(|at| plot.contains(*at)) {
        painter.line_segment([pos2(at.x, plot.top()), pos2(at.x, plot.bottom())], Stroke::new(1.0, p.muted));
        let t = t0 + (at.x - plot.left()) / plot.width() * window;
        let mut lines = vec![ago(now - t)];
        let slack = 6.0 / plot.width() * window;
        for s in members {
            if let Some(v) = nearest_in_window(&s.points, t0, t, slack) {
                lines.push(format!("{}: {}", s.label, format_value(v as f64, &s.unit, s.decimals)));
            }
        }
        let text = lines.join("\n");
        let galley = painter.layout_no_wrap(text, theme::regular(theme::body() - 1.0), p.text);
        let mut pos = at + vec2(12.0, 12.0);
        if pos.x + galley.size().x + 12.0 > rect.right() {
            pos.x = at.x - galley.size().x - 18.0;
        }
        if pos.y + galley.size().y + 8.0 > rect.bottom() {
            pos.y = at.y - galley.size().y - 14.0;
        }
        let bg = Rect::from_min_size(pos - vec2(6.0, 4.0), galley.size() + vec2(12.0, 8.0));
        painter.rect_filled(bg, egui::CornerRadius::same(3), p.header);
        painter.rect_stroke(bg, egui::CornerRadius::same(3), Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
        painter.galley(pos, galley, p.text);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_back_from_now() {
        assert_eq!(ago(0.0), "now");
        assert_eq!(ago(300.0), "-5:00");
        assert_eq!(ago(75.0), "-1:15");
    }

    #[test]
    fn a_flat_line_still_gets_a_range() {
        let (lo, hi) = y_range([40.0f32, 40.0].into_iter()).unwrap();
        assert!(lo < 40.0 && hi > 40.0);
        assert!(y_range([f32::NAN].into_iter()).is_none());
        let (lo, hi) = y_range([10.0f32, 20.0].into_iter()).unwrap();
        assert!(lo < 10.0 && hi > 20.0 && hi - lo < 12.0);
    }

    #[test]
    fn a_nearly_flat_line_gets_labels_that_differ() {
        // Virtual memory at 5.6 to 5.7 %: a step of 0.027.
        assert_eq!(axis_decimals(1, 0.027), 2);
        assert_eq!(axis_decimals(0, 0.5), 1);
        // Room enough keeps the sensor's own.
        assert_eq!(axis_decimals(1, 2.6), 1);
        assert_eq!(axis_decimals(0, 152.0), 0);
        assert_eq!(axis_decimals(1, 0.0), 1);
    }

    #[test]
    fn hover_ignores_points_outside_the_visible_window() {
        let pts = [(10.0, 99.0), (50.0, 40.0), (60.0, 50.0)];
        assert_eq!(nearest_in_window(&pts, 40.0, 42.0, 0.5), Some(40.0));
        assert_eq!(nearest_in_window(&pts, 40.0, 56.0, 0.5), Some(50.0));
        assert_eq!(nearest_in_window(&pts, 70.0, 75.0, 0.5), None);
    }

    #[test]
    fn hover_says_nothing_where_nothing_was_measured() {
        // Readings a second apart from 200 s in, on a five-minute graph that starts at 0.
        let pts = [(200.0, 1.0), (201.0, 2.0), (202.0, 3.0)];
        assert_eq!(nearest_in_window(&pts, 0.0, 50.0, 0.5), None);
        assert_eq!(nearest_in_window(&pts, 0.0, 199.5, 0.5), Some(1.0));
        // The newest reading stands until the next is due.
        assert_eq!(nearest_in_window(&pts, 0.0, 202.9, 0.5), Some(3.0));
        assert_eq!(nearest_in_window(&pts, 0.0, 210.0, 0.5), None);
        // One reading alone answers for the few pixels its dot covers.
        assert_eq!(nearest_in_window(&pts[..1], 0.0, 200.4, 0.5), Some(1.0));
        assert_eq!(nearest_in_window(&pts[..1], 0.0, 203.0, 0.5), None);
    }
}

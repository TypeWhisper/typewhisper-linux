//! Statistics, as on macOS: for the week, the month or all time, how much
//! was dictated, how fast, in which apps and with which models, and when.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};

use crate::statistics::{self, ChartDay, Period, Report, Share};

/// The weekdays of the time of day chart, Monday first, as on macOS.
const WEEKDAYS: [&str; 7] = [
    tw_platform::i18n::n_("Mon"),
    tw_platform::i18n::n_("Tue"),
    tw_platform::i18n::n_("Wed"),
    tw_platform::i18n::n_("Thu"),
    tw_platform::i18n::n_("Fri"),
    tw_platform::i18n::n_("Sat"),
    tw_platform::i18n::n_("Sun"),
];
const CHART_HEIGHT: i32 = 180;
/// The side of an hour's square in the time of day chart.
const CELL: i32 = 14;
/// The widest bar of the activity chart.
const MAX_BAR_WIDTH: f64 = 32.0;

/// A value with its title, as the cards on macOS show them.
pub struct Card {
    pub widget: gtk::Box,
    title: String,
    value: gtk::Label,
    trend: gtk::Label,
}

impl Card {
    pub fn new(title: &str) -> Self {
        let heading = gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption-heading", "dim-label"])
            .build();
        let value = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["title-2", "numeric"])
            .build();
        let trend = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["caption", "numeric"])
            .visible(false)
            .build();
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        widget.add_css_class("card");
        widget.add_css_class("tw-stat");
        widget.append(&heading);
        widget.append(&value);
        widget.append(&trend);
        widget.set_accessible_role(gtk::AccessibleRole::Group);
        Self {
            widget,
            title: title.to_owned(),
            value,
            trend,
        }
    }

    /// Shows `value`, "—" for none, and the change from the period before.
    pub fn show(&self, value: Option<String>, trend: Option<f64>) {
        let value = value.unwrap_or_else(|| "—".into());
        self.value.set_label(&value);
        let trend_text = trend.filter(|t| t.is_finite()).map(|percent| {
            let rounded = percent.round() as i64;
            let (arrow, class, other) = if rounded >= 0 {
                ("↑", "success", "error")
            } else {
                ("↓", "error", "success")
            };
            self.trend.remove_css_class(other);
            self.trend.add_css_class(class);
            format!("{arrow} {}%", rounded.abs())
        });
        self.trend.set_visible(trend_text.is_some());
        self.trend
            .set_label(trend_text.as_deref().unwrap_or_default());
        let mut description = format!("{}: {value}", self.title);
        if let Some(trend) = trend_text {
            description.push_str(&format!(", {trend}"));
        }
        self.widget
            .update_property(&[gtk::accessible::Property::Label(&description)]);
    }
}

/// The cards in a grid that wraps in narrow windows.
pub fn card_grid(cards: &[&Card], columns: u32) -> gtk::FlowBox {
    let grid = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(2)
        .max_children_per_line(columns)
        .row_spacing(12)
        .column_spacing(12)
        .build();
    for card in cards {
        grid.append(&card.widget);
    }
    // The cards are not buttons; the grid's children need no focus.
    let mut child = grid.first_child();
    while let Some(widget) = child {
        widget.set_focusable(false);
        child = widget.next_sibling();
    }
    grid
}

/// What the Activity chart shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Words,
    RecordingTime,
}

impl Metric {
    fn title(self) -> String {
        match self {
            Metric::Words => tr("Words"),
            Metric::RecordingTime => tr("Recording Time"),
        }
    }

    /// A number of words, or a time in seconds.
    fn amount(self, value: f64) -> String {
        match self {
            Metric::Words => (value as u64).to_string(),
            Metric::RecordingTime => {
                statistics::recording_time(value).unwrap_or_else(|| "0s".into())
            }
        }
    }
}

pub struct StatisticsPage {
    pub page: adw::PreferencesPage,
    /// Week, Month or All Time, by the names `week`, `month` and `all`.
    pub period: adw::ToggleGroup,
    empty: adw::PreferencesGroup,
    groups: Vec<adw::PreferencesGroup>,
    days_active: Card,
    current_streak: Card,
    longest_streak: Card,
    transcriptions: Card,
    words: Card,
    recording_time: Card,
    wpm: Card,
    apps: Card,
    saved: Card,
    metric: adw::ToggleGroup,
    chart: gtk::DrawingArea,
    chart_stack: gtk::Stack,
    chart_days: Rc<RefCell<Vec<ChartDay>>>,
    top_apps: adw::PreferencesGroup,
    top_app_rows: RefCell<Vec<gtk::Widget>>,
    heatmap_stack: gtk::Stack,
    /// The squares of the time of day chart, by weekday and hour.
    cells: Vec<Vec<gtk::Box>>,
    models: adw::PreferencesGroup,
    model_rows: RefCell<Vec<gtk::Widget>>,
}

impl StatisticsPage {
    pub fn new() -> Rc<Self> {
        let period = toggles(&[
            ("week", tr("Week")),
            ("month", tr("Month")),
            ("all", tr("All Time")),
        ]);
        period.set_halign(gtk::Align::Center);
        period.set_active_name(Some("all"));
        period
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr("Period"))]);
        let period_group = adw::PreferencesGroup::new();
        period_group.add(&period);

        let empty = adw::PreferencesGroup::new();
        empty.add(
            &adw::StatusPage::builder()
                .icon_name("x-office-presentation-symbolic")
                .description(tr(
                    "Your statistics will appear here after your first transcription.",
                ))
                .css_classes(["compact"])
                .build(),
        );

        let days_active = Card::new(&tr("Days Active"));
        let current_streak = Card::new(&tr("Current Streak"));
        let longest_streak = Card::new(&tr("Longest Streak"));
        let transcriptions = Card::new(&tr("Transcriptions"));
        let words = Card::new(&tr("Words"));
        let recording_time = Card::new(&tr("Recording Time"));
        let wpm = Card::new(&tr("Avg. WPM"));
        let apps = Card::new(&tr("Apps Used"));
        let saved = Card::new(&tr("Time Saved"));
        let cards = adw::PreferencesGroup::new();
        cards.add(&card_grid(
            &[
                &days_active,
                &current_streak,
                &longest_streak,
                &transcriptions,
                &words,
                &recording_time,
                &wpm,
                &apps,
                &saved,
            ],
            3,
        ));

        let metric = toggles(&[
            ("words", tr("Words")),
            ("recording-time", tr("Recording Time")),
        ]);
        metric.set_active_name(Some("words"));
        metric.set_valign(gtk::Align::Center);
        metric
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr("Activity"))]);
        let chart = gtk::DrawingArea::builder()
            .content_height(CHART_HEIGHT)
            .hexpand(true)
            .has_tooltip(true)
            .css_classes(["accent"])
            .build();
        chart.set_accessible_role(gtk::AccessibleRole::Img);
        let chart_stack = framed(&chart, &tr("No activity in this period."));
        let activity = adw::PreferencesGroup::builder()
            .title(tr("Activity"))
            .build();
        activity.set_header_suffix(Some(&metric));
        activity.add(&chart_stack);

        let top_apps = adw::PreferencesGroup::builder()
            .title(tr("Top Apps"))
            .build();

        let (heatmap, cells) = heatmap();
        // Scrolls sideways only where the window is narrower than the chart.
        let heatmap_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .hexpand(true)
            .child(&heatmap)
            .build();
        let heatmap_stack = framed(&heatmap_scroll, &tr("No activity for this period."));
        let time_of_day = adw::PreferencesGroup::builder()
            .title(tr("Usage by Time of Day"))
            .build();
        time_of_day.add(&heatmap_stack);

        let models = adw::PreferencesGroup::builder()
            .title(tr("Models Used"))
            .build();

        let page = adw::PreferencesPage::new();
        let groups = vec![
            cards,
            activity,
            top_apps.clone(),
            time_of_day,
            models.clone(),
        ];
        page.add(&period_group);
        page.add(&empty);
        for group in &groups {
            page.add(group);
        }
        let this = Rc::new(Self {
            page,
            period,
            empty,
            groups,
            days_active,
            current_streak,
            longest_streak,
            transcriptions,
            words,
            recording_time,
            wpm,
            apps,
            saved,
            metric,
            chart,
            chart_stack,
            chart_days: Rc::default(),
            top_apps,
            top_app_rows: RefCell::default(),
            heatmap_stack,
            cells,
            models,
            model_rows: RefCell::default(),
        });
        this.draw_charts();
        this.metric.connect_active_name_notify(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.chart.queue_draw();
                this.describe_chart();
            }
        ));
        this
    }

    /// The period the user picked.
    pub fn chosen_period(&self) -> Period {
        match self.period.active_name().as_deref() {
            Some("week") => Period::Week,
            Some("month") => Period::Month,
            _ => Period::AllTime,
        }
    }

    fn metric(&self) -> Metric {
        match self.metric.active_name().as_deref() {
            Some("recording-time") => Metric::RecordingTime,
            _ => Metric::Words,
        }
    }

    pub fn show(&self, report: &Report) {
        self.empty.set_visible(!report.has_any_data);
        for group in &self.groups {
            group.set_visible(report.has_any_data);
        }
        let trend = report.trend.clone().unwrap_or_default();
        let summary = &report.summary;
        self.days_active
            .show(Some(report.days_active.to_string()), None);
        self.current_streak
            .show(Some(days(report.current_streak)), None);
        self.longest_streak
            .show(Some(days(report.longest_streak)), None);
        self.transcriptions.show(
            Some(summary.transcriptions.to_string()),
            trend.transcriptions,
        );
        self.words
            .show(Some(summary.words.to_string()), trend.words);
        self.recording_time
            .show(statistics::recording_time(summary.seconds), trend.seconds);
        let wpm = summary.wpm();
        self.wpm
            .show((wpm > 0.0).then(|| (wpm as u64).to_string()), trend.wpm);
        self.apps
            .show(Some(summary.apps.len().to_string()), trend.apps);
        self.saved.show(
            statistics::time_saved(summary.saved_minutes()),
            trend.saved_minutes,
        );

        let any_activity = report.chart.iter().any(|d| d.words > 0 || d.seconds > 0.0);
        *self.chart_days.borrow_mut() = report.chart.clone();
        self.chart_stack
            .set_visible_child_name(if any_activity { "chart" } else { "empty" });
        self.chart.queue_draw();
        self.describe_chart();

        let any_hour = report.hours.iter().flatten().any(|&c| c > 0);
        self.heatmap_stack
            .set_visible_child_name(if any_hour { "chart" } else { "empty" });
        let peak = report
            .hours
            .iter()
            .flatten()
            .copied()
            .max()
            .unwrap_or(0)
            .max(1) as f64;
        for (weekday, counts) in report.hours.iter().enumerate() {
            for (hour, &count) in counts.iter().enumerate() {
                let cell = &self.cells[weekday][hour];
                cell.set_opacity(if count == 0 {
                    0.12
                } else {
                    0.3 + 0.7 * count as f64 / peak
                });
                let text = format!(
                    "{} {hour:02}:00, {}",
                    tr(WEEKDAYS[weekday]),
                    tr_with("Transcriptions: {count}", &[("count", &count.to_string())])
                );
                cell.set_tooltip_text(Some(&text));
                cell.update_property(&[gtk::accessible::Property::Label(&text)]);
            }
        }

        show_shares(
            &self.top_apps,
            &self.top_app_rows,
            &report.top_apps,
            &tr("No app usage data for this period."),
        );
        show_shares(
            &self.models,
            &self.model_rows,
            &report.models,
            &tr("No transcription data for this period."),
        );
    }

    /// Tells screen readers the total and the busiest day, as on macOS.
    fn describe_chart(&self) {
        let days = self.chart_days.borrow();
        let metric = self.metric();
        let value = |day: &ChartDay| match metric {
            Metric::Words => day.words as f64,
            Metric::RecordingTime => day.seconds,
        };
        let total: f64 = days.iter().map(value).sum();
        let peak = days
            .iter()
            .max_by(|a, b| value(a).total_cmp(&value(b)))
            .filter(|day| value(day) > 0.0);
        let description = match peak {
            Some(peak) => tr_with(
                "Activity chart, {metric}, {total} in total, peak {peak} on {day}.",
                &[
                    ("metric", &metric.title()),
                    ("total", &metric.amount(total)),
                    ("peak", &metric.amount(value(peak))),
                    ("day", &day_text(peak.day)),
                ],
            ),
            None => tr("No activity in this period."),
        };
        self.chart
            .update_property(&[gtk::accessible::Property::Label(&description)]);
    }

    fn draw_charts(self: &Rc<Self>) {
        let days = Rc::clone(&self.chart_days);
        let page = Rc::downgrade(self);
        self.chart.set_draw_func(move |area, cairo, width, height| {
            let metric = page.upgrade().map_or(Metric::Words, |p| p.metric());
            draw_bars(area, cairo, width, height, &days.borrow(), metric);
        });
        let days = Rc::clone(&self.chart_days);
        let page = Rc::downgrade(self);
        self.chart
            .connect_query_tooltip(move |area, x, _, _, tooltip| {
                let days = days.borrow();
                if days.is_empty() {
                    return false;
                }
                let slot = f64::from(area.width()) / days.len() as f64;
                let Some(day) = days.get((f64::from(x) / slot) as usize) else {
                    return false;
                };
                let metric = page.upgrade().map_or(Metric::Words, |p| p.metric());
                let amount = match metric {
                    Metric::Words => metric.amount(day.words as f64),
                    Metric::RecordingTime => metric.amount(day.seconds),
                };
                tooltip.set_text(Some(&format!("{}: {amount}", day_text(day.day))));
                true
            });
    }
}

/// A segmented control, as on macOS.
fn toggles(choices: &[(&str, String)]) -> adw::ToggleGroup {
    let group = adw::ToggleGroup::new();
    for (name, label) in choices {
        group.add(adw::Toggle::builder().name(*name).label(label).build());
    }
    group
}

/// A chart in a card, or the text that says why there is none.
fn framed(chart: &impl IsA<gtk::Widget>, empty: &str) -> gtk::Stack {
    let stack = gtk::Stack::builder()
        .vhomogeneous(false)
        .css_classes(["card"])
        .build();
    let padded = gtk::Box::builder()
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    padded.append(chart);
    stack.add_named(&padded, Some("chart"));
    stack.add_named(
        &gtk::Label::builder()
            .label(empty)
            .wrap(true)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .css_classes(["dim-label"])
            .build(),
        Some("empty"),
    );
    stack
}

/// The rows of Top Apps or Models Used: the name, a bar for its share, the
/// count and the percentage.
fn show_shares(
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<gtk::Widget>>,
    shares: &[Share],
    empty: &str,
) {
    for row in rows.borrow_mut().drain(..) {
        group.remove(&row);
    }
    let mut added: Vec<gtk::Widget> = Vec::new();
    if shares.is_empty() {
        let row = adw::ActionRow::builder()
            .title(empty)
            .css_classes(["dim-label"])
            .build();
        group.add(&row);
        added.push(row.upcast());
    }
    for share in shares {
        let bar = gtk::LevelBar::builder()
            .min_value(0.0)
            .max_value(100.0)
            .value(share.percent)
            .width_request(96)
            .valign(gtk::Align::Center)
            .build();
        // The bar repeats the percentage beside it.
        bar.set_accessible_role(gtk::AccessibleRole::Presentation);
        let numbers = gtk::Label::builder()
            .label(format!("{} · {:.0}%", share.count, share.percent))
            .width_chars(10)
            .xalign(1.0)
            .css_classes(["numeric", "dim-label"])
            .build();
        let row = adw::ActionRow::builder()
            .title(&share.label)
            .use_markup(false)
            .title_lines(1)
            .build();
        row.add_suffix(&bar);
        row.add_suffix(&numbers);
        group.add(&row);
        added.push(row.upcast());
    }
    *rows.borrow_mut() = added;
}

/// Days of a streak, `3d`, as on macOS.
fn days(count: u64) -> String {
    tr_with("{days}d", &[("days", &count.to_string())])
}

/// A day in the locale's format.
fn day_text(day: statistics::Day) -> String {
    let (year, month, date) = day.date();
    glib::DateTime::from_local(year as i32, month as i32, date as i32, 12, 0, 0.0)
        .and_then(|time| time.format("%x"))
        .map(|text| text.to_string())
        .unwrap_or_else(|_| day.text())
}

/// One bar per day, from the bottom, scaled to the busiest day.
fn draw_bars(
    area: &gtk::DrawingArea,
    cairo: &gtk::cairo::Context,
    width: i32,
    height: i32,
    days: &[ChartDay],
    metric: Metric,
) {
    if days.is_empty() {
        return;
    }
    let value = |day: &ChartDay| match metric {
        Metric::Words => day.words as f64,
        Metric::RecordingTime => day.seconds,
    };
    let peak = days.iter().map(value).fold(0.0, f64::max);
    if peak <= 0.0 {
        return;
    }
    let accent = area.color();
    let (width, height) = (f64::from(width), f64::from(height));
    let slot = width / days.len() as f64;
    let gap = (slot * 0.25).min(4.0);
    // A few days would give bars as wide as the chart.
    let bar_width = (slot - gap).clamp(1.0, MAX_BAR_WIDTH);
    // A faint line along the bottom, so that empty days show.
    cairo.set_source_rgba(
        f64::from(accent.red()),
        f64::from(accent.green()),
        f64::from(accent.blue()),
        0.25,
    );
    cairo.rectangle(0.0, height - 1.0, width, 1.0);
    let _ = cairo.fill();
    cairo.set_source_rgba(
        f64::from(accent.red()),
        f64::from(accent.green()),
        f64::from(accent.blue()),
        f64::from(accent.alpha()),
    );
    for (index, day) in days.iter().enumerate() {
        let amount = value(day);
        if amount <= 0.0 {
            continue;
        }
        let bar = (amount / peak * (height - 2.0)).max(2.0);
        let x = index as f64 * slot + (slot - bar_width) / 2.0;
        rounded_top(cairo, x, height - bar, bar_width, bar);
        let _ = cairo.fill();
    }
}

fn rounded_top(cairo: &gtk::cairo::Context, x: f64, y: f64, width: f64, height: f64) {
    let radius = (width / 2.0).min(3.0).min(height);
    cairo.new_sub_path();
    cairo.move_to(x, y + height);
    cairo.line_to(x, y + radius);
    cairo.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        1.5 * std::f64::consts::PI,
    );
    cairo.line_to(x + width - radius, y);
    cairo.arc(
        x + width - radius,
        y + radius,
        radius,
        1.5 * std::f64::consts::PI,
        0.0,
    );
    cairo.line_to(x + width, y + height);
    cairo.close_path();
}

/// The time of day chart: a row of squares per weekday, a column per hour,
/// the stronger the more transcriptions; hours along the bottom, every six.
fn heatmap() -> (gtk::Grid, Vec<Vec<gtk::Box>>) {
    let grid = gtk::Grid::builder()
        .row_spacing(3)
        .column_spacing(3)
        .halign(gtk::Align::Center)
        .build();
    let mut cells = Vec::new();
    for (weekday, name) in WEEKDAYS.iter().enumerate() {
        let label = gtk::Label::builder()
            .label(tr(name))
            .xalign(0.0)
            .margin_end(6)
            .css_classes(["caption", "dim-label"])
            .build();
        grid.attach(&label, 0, weekday as i32, 1, 1);
        let mut row = Vec::new();
        for hour in 0..24 {
            let cell = gtk::Box::builder()
                .width_request(CELL)
                .height_request(CELL)
                .build();
            cell.add_css_class("tw-heat");
            cell.set_accessible_role(gtk::AccessibleRole::Img);
            grid.attach(&cell, hour + 1, weekday as i32, 1, 1);
            row.push(cell);
        }
        cells.push(row);
    }
    for hour in [0, 6, 12, 18] {
        let label = gtk::Label::builder()
            .label(format!("{hour:02}"))
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build();
        grid.attach(&label, hour + 1, 7, 3, 1);
    }
    (grid, cells)
}

//! "Sound", "Audio Ducking" and "Media Pause" on Dictation, after the macOS
//! app's sections.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};

use super::{icon_button, show_full_choices, switch_row};
use crate::sounds::{Available, Choice, Event, menu};

type OnChoose = Box<dyn Fn(Event, Choice)>;
type OnEvent = Box<dyn Fn(Event)>;

/// The highest volume the slider offers during a recording, as on macOS.
pub const MAX_DUCKING_LEVEL: f64 = 0.5;
/// The volume during a recording until one is chosen, as on macOS.
pub const DEFAULT_DUCKING_LEVEL: f64 = 0.2;

/// The share of their volume the other apps keep during a recording, from
/// the saved value, as the slider shows it: in its range, in its steps of
/// 5%, and 20% while none is saved. A recording uses the same.
pub fn ducking_level(saved: Option<f64>) -> f64 {
    let level = saved
        .filter(|l| l.is_finite())
        .unwrap_or(DEFAULT_DUCKING_LEVEL);
    (level.clamp(0.0, MAX_DUCKING_LEVEL) * 20.0).round() / 20.0
}

/// The menu of one event's sound, with its preview and add buttons.
struct EventRow {
    event: Event,
    combo: adw::ComboRow,
    names: gtk::StringList,
    /// The choices of the menu, in its order.
    choices: RefCell<Vec<Choice>>,
}

pub struct SoundGroup {
    pub group: adw::PreferencesGroup,
    pub enabled: adw::SwitchRow,
    rows: Vec<EventRow>,
    /// Set while the group shows a state, so that only the user's choices count.
    showing: Cell<bool>,
    on_choose: RefCell<Option<OnChoose>>,
    on_preview: RefCell<Option<OnEvent>>,
    on_add: RefCell<Option<OnEvent>>,
}

impl SoundGroup {
    pub fn new() -> Rc<Self> {
        let enabled = switch_row(
            &tr("Play sound feedback"),
            &tr("Plays a sound when recording starts and when transcription completes."),
            "audio-volume-high-symbolic",
        );
        let group = adw::PreferencesGroup::builder().title(tr("Sound")).build();
        group.add(&enabled);
        let rows: Vec<EventRow> = Event::ALL
            .iter()
            .map(|&event| {
                let names = gtk::StringList::new(&[]);
                let combo = adw::ComboRow::builder()
                    .title(event.title())
                    .model(&names)
                    .build();
                combo.add_prefix(&gtk::Image::from_icon_name(icon(event)));
                show_full_choices(&combo);
                group.add(&combo);
                EventRow {
                    event,
                    combo,
                    names,
                    choices: RefCell::default(),
                }
            })
            .collect();
        let this = Rc::new(Self {
            group,
            enabled,
            rows,
            showing: Cell::new(false),
            on_choose: RefCell::default(),
            on_preview: RefCell::default(),
            on_add: RefCell::default(),
        });
        for row in &this.rows {
            let title = row.event.title();
            let event = [("event", title.as_str())];
            let preview = icon_button(
                "media-playback-start-symbolic",
                &tr("Preview sound"),
                &tr_with("Preview sound for {event}", &event),
            );
            let add = icon_button(
                "list-add-symbolic",
                &tr("Add custom sound"),
                &tr_with("Add custom sound for {event}", &event),
            );
            row.combo.add_suffix(&preview);
            row.combo.add_suffix(&add);
            let (weak, id) = (Rc::downgrade(&this), row.event);
            preview.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade()
                    && let Some(preview) = this.on_preview.borrow().as_ref()
                {
                    preview(id);
                }
            });
            let weak = Rc::downgrade(&this);
            add.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade()
                    && let Some(add) = this.on_add.borrow().as_ref()
                {
                    add(id);
                }
            });
            let weak = Rc::downgrade(&this);
            row.combo.connect_selected_notify(move |combo| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.showing.get() {
                    return;
                }
                let choice = this
                    .row(id)
                    .and_then(|r| r.choices.borrow().get(combo.selected() as usize).cloned());
                if let Some(choice) = choice
                    && let Some(choose) = this.on_choose.borrow().as_ref()
                {
                    choose(id, choice);
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.enabled.connect_active_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.show_menus();
            }
        });
        this
    }

    fn row(&self, event: Event) -> Option<&EventRow> {
        self.rows.iter().find(|r| r.event == event)
    }

    /// `choose` gets the sound the user picks for an event.
    pub fn connect_choose(&self, choose: impl Fn(Event, Choice) + 'static) {
        *self.on_choose.borrow_mut() = Some(Box::new(choose));
    }

    pub fn connect_preview(&self, preview: impl Fn(Event) + 'static) {
        *self.on_preview.borrow_mut() = Some(Box::new(preview));
    }

    pub fn connect_add(&self, add: impl Fn(Event) + 'static) {
        *self.on_add.borrow_mut() = Some(Box::new(add));
    }

    /// Fills the menus and selects each event's sound.
    pub fn show(&self, available: &Available, chosen: &[(Event, Choice)]) {
        self.showing.set(true);
        for row in &self.rows {
            let Some((_, choice)) = chosen.iter().find(|(e, _)| *e == row.event) else {
                continue;
            };
            let items = menu(row.event, available, choice);
            let titles: Vec<&str> = items.iter().map(|(_, t)| t.as_str()).collect();
            row.names.splice(0, row.names.n_items(), &titles);
            // The first match, so the app's own sound for the event shows as
            // the default, as on macOS.
            let selected = items.iter().position(|(c, _)| c == choice).unwrap_or(0);
            *row.choices.borrow_mut() = items.into_iter().map(|(c, _)| c).collect();
            row.combo.set_selected(selected as u32);
        }
        self.showing.set(false);
        self.show_menus();
    }

    /// The menus show only while sounds play, as on macOS.
    fn show_menus(&self) {
        let enabled = self.enabled.is_active();
        for row in &self.rows {
            row.combo.set_visible(enabled);
        }
    }
}

fn icon(event: Event) -> &'static str {
    match event {
        Event::RecordingStarted => "media-record-symbolic",
        Event::TranscriptionSuccess => "object-select-symbolic",
        Event::Error => "dialog-error-symbolic",
    }
}

/// The slider's value as the language writes a percentage: "20%", or "20 %"
/// in German.
fn percent_text(value: f64) -> String {
    tr_with("{percent}%", &[("percent", &format!("{value:.0}"))])
}

/// "Audio Ducking": the switch, and the volume the other apps keep while a
/// dictation records, which shows only while it is on.
pub struct DuckingGroup {
    pub group: adw::PreferencesGroup,
    pub enabled: adw::SwitchRow,
    pub level: gtk::Scale,
    level_row: adw::ActionRow,
    unavailable: adw::ActionRow,
    /// Copies [`override_command`].
    pub copy_command: gtk::Button,
}

impl DuckingGroup {
    pub fn new() -> Self {
        let enabled = switch_row(
            &tr("Reduce system volume during recording"),
            "",
            "audio-volume-low-symbolic",
        );
        let level = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            0.0,
            MAX_DUCKING_LEVEL * 100.0,
            5.0,
        );
        level.set_digits(0);
        level.set_draw_value(true);
        level.set_value_pos(gtk::PositionType::Right);
        level.set_format_value_func(|_, value| percent_text(value));
        level.set_width_request(180);
        level.set_valign(gtk::Align::Center);
        level.update_property(&[gtk::accessible::Property::Label(&tr(
            "Volume during recording",
        ))]);
        level.connect_value_changed(|scale| {
            // In steps of 5%, as on macOS.
            let snapped = (scale.value() / 5.0).round() * 5.0;
            if snapped != scale.value() {
                scale.set_value(snapped);
                return;
            }
            scale.update_property(&[gtk::accessible::Property::ValueText(&percent_text(snapped))]);
        });
        // The speakers at both ends, as on macOS.
        let slider = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        let quiet = gtk::Image::from_icon_name("audio-volume-muted-symbolic");
        quiet.add_css_class("dim-label");
        let loud = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        loud.add_css_class("dim-label");
        slider.append(&quiet);
        slider.append(&level);
        slider.append(&loud);
        let level_row = adw::ActionRow::builder()
            .title(tr("Volume during recording"))
            .subtitle(tr(
                "Percentage of your current volume to use during recording. 0% mutes completely.",
            ))
            .build();
        level_row.add_prefix(&gtk::Image::from_icon_name("audio-volume-medium-symbolic"));
        level_row.add_suffix(&slider);
        let unavailable = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr("Other apps keep their volume in the Flatpak"))
            .subtitle(tr_with(
                "PipeWire lets a Flatpak app change other apps' volume only with access to all \
                 devices. To allow that, run {command} and restart TypeWhisper. Media Pause \
                 works without it.",
                &[("command", &override_command())],
            ))
            .title_lines(0)
            .subtitle_lines(0)
            .css_classes(["warning"])
            .visible(false)
            .build();
        unavailable.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        let copy_command = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(tr("Copy"))
            .build();
        copy_command.add_css_class("flat");
        copy_command.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Copy {name} command",
            &[("name", "flatpak override")],
        ))]);
        unavailable.add_suffix(&copy_command);
        let group = adw::PreferencesGroup::builder()
            .title(tr("Audio Ducking"))
            .build();
        group.add(&enabled);
        group.add(&level_row);
        group.add(&unavailable);
        let row = level_row.clone();
        enabled.connect_active_notify(move |switch| row.set_visible(switch.is_active()));
        level_row.set_visible(false);
        Self {
            group,
            enabled,
            level,
            level_row,
            unavailable,
            copy_command,
        }
    }

    /// Says below the switch that ducking does nothing, while the audio
    /// server lets the app change only its own volume, also while it is
    /// off, so that this is clear before turning it on.
    pub fn show_unavailable(&self, unavailable: bool) {
        self.unavailable.set_visible(unavailable);
    }

    /// Shows the setting; `level` is what [`ducking_level`] gives.
    pub fn show(&self, enabled: bool, level: f64) {
        self.enabled.set_active(enabled);
        self.level_row.set_visible(enabled);
        self.level.set_value((level * 100.0).round());
    }

    /// The fraction of the volume the slider leaves.
    pub fn level(&self) -> f64 {
        self.level.value() / 100.0
    }
}

/// The command that lets this Flatpak use all devices, and with them other
/// apps' volume.
pub fn override_command() -> String {
    let app = std::env::var("FLATPAK_ID").unwrap_or_else(|_| crate::APP_ID.to_owned());
    format!("flatpak override --user --device=all {app}")
}

/// "Media Pause".
pub fn media_pause_group() -> (adw::PreferencesGroup, adw::SwitchRow) {
    let enabled = switch_row(
        &tr("Pause media playback during recording"),
        &tr(
            "Automatically pauses music and videos while recording and resumes when done. Uses \
             the desktop's media controls (MPRIS), which most players support.",
        ),
        "media-playback-pause-symbolic",
    );
    let group = adw::PreferencesGroup::builder()
        .title(tr("Media Pause"))
        .build();
    group.add(&enabled);
    (group, enabled)
}

#[cfg(test)]
mod tests {
    use super::ducking_level;

    #[test]
    fn a_recording_uses_the_level_the_slider_shows() {
        assert_eq!(ducking_level(None), 0.2);
        assert_eq!(ducking_level(Some(0.23)), 0.25);
        assert_eq!(ducking_level(Some(0.75)), 0.5);
        assert_eq!(ducking_level(Some(-1.0)), 0.0);
        assert_eq!(ducking_level(Some(0.05)), 0.05);
    }
}

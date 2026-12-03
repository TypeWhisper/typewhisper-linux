//! "Microphone" on Dictation, after the macOS app's section: the input
//! device, the microphone priority list, the pre-roll, the microphone gain
//! and the microphone test with its level.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::audio::LevelMeter;
use tw_platform::gain::{self, GainMode, GainSetting};
use tw_platform::i18n::{tr, tr_with};

use crate::microphone_priority::{Edit, Priority};
use crate::waveform::{self, BarModel};

use level::LevelBars;

type OnEdit = Box<dyn Fn(Edit)>;
type OnTest = Box<dyn Fn()>;
type OnGain = Box<dyn Fn(GainSetting)>;

/// How often screen readers learn the level, which changes 30 times a second.
const LEVEL_ANNOUNCEMENT: Duration = Duration::from_millis(250);

/// What a notice below the test says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A microphone went away, in orange as on macOS.
    Warning,
    /// The test failed, in red.
    Error,
}

pub struct MicrophoneGroup {
    pub group: adw::PreferencesGroup,
    device: adw::ComboRow,
    device_names: gtk::StringList,
    /// The source names of the picker's microphones, after "System Default".
    device_ids: RefCell<Vec<String>>,
    priority: adw::ExpanderRow,
    priority_rows: RefCell<Vec<adw::ActionRow>>,
    add_menu: gio::Menu,
    /// "Start speaking right away", or "Faster Bluetooth start" in its place
    /// while dictations record from a Bluetooth headset, as on macOS.
    pub preroll: adw::SwitchRow,
    pub bluetooth_start: adw::SwitchRow,
    /// Below both switches, as only one of them shows at a time: they do
    /// nothing while the screen lock is not known.
    preroll_unavailable: adw::ActionRow,
    gain_mode: adw::ComboRow,
    /// The manual gain, shown only for "Manual".
    boost_row: adw::ActionRow,
    boost: gtk::Scale,
    boost_value: gtk::Label,
    level_row: adw::ActionRow,
    level: LevelBars,
    /// The tick that draws the level, while the test runs.
    tick: RefCell<Option<gtk::TickCallbackId>>,
    test: adw::ButtonRow,
    notice: adw::ActionRow,
    /// The state last shown, so that an unrelated change, such as another
    /// default input, leaves an open picker alone.
    shown: RefCell<Option<Priority>>,
    /// Set while the group shows a state, so that only the user's changes count.
    showing: Cell<bool>,
    on_edit: RefCell<Option<OnEdit>>,
    on_test: RefCell<Option<OnTest>>,
    on_gain: RefCell<Option<OnGain>>,
}

impl MicrophoneGroup {
    pub fn new() -> Rc<Self> {
        let device_names = gtk::StringList::new(&[&tr("System Default")]);
        let device = adw::ComboRow::builder()
            .title(tr("Input Device"))
            .model(&device_names)
            .build();
        device.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        let priority = adw::ExpanderRow::builder()
            .title(tr("Microphone Priority"))
            .expanded(true)
            .visible(false)
            .build();
        priority.add_prefix(&gtk::Image::from_icon_name("view-sort-ascending-symbolic"));

        let add_menu = gio::Menu::new();
        let add_button = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(tr("Add Microphone"))
            .menu_model(&add_menu)
            .valign(gtk::Align::Center)
            .build();
        add_button.add_css_class("flat");
        add_button.update_property(&[gtk::accessible::Property::Label(&tr("Add Microphone"))]);
        let add = adw::ActionRow::builder()
            .title(tr("Add Microphone"))
            .activatable_widget(&add_button)
            .build();
        add.add_suffix(&add_button);

        let preroll = adw::SwitchRow::builder()
            .title(tr("Start speaking right away"))
            .subtitle(tr(
                "Keeps the microphone running between dictations and holds the last half \
                 second of audio in memory only, so your first words are not cut off. Nothing \
                 is saved, sent, or processed until you start dictating. The desktop shows the \
                 microphone as in use while this is enabled.",
            ))
            .build();
        preroll.add_prefix(&gtk::Image::from_icon_name("media-seek-backward-symbolic"));
        let bluetooth_start = adw::SwitchRow::builder()
            .title(tr("Faster Bluetooth start"))
            .subtitle(tr(
                "Keeps the Bluetooth microphone active between dictations. Audio between \
                 dictations is discarded. The desktop shows the microphone as in use, the \
                 headset uses more battery, and its audio stays in call-quality mode.",
            ))
            .visible(false)
            .build();
        bluetooth_start.add_prefix(&gtk::Image::from_icon_name("bluetooth-active-symbolic"));
        let preroll_unavailable = adw::ActionRow::builder()
            .title(tr(
                "The microphone stays closed between dictations: TypeWhisper cannot ask logind \
                 whether the screen is locked.",
            ))
            .title_lines(0)
            .use_markup(false)
            .css_classes(["warning"])
            .visible(false)
            .build();
        preroll_unavailable.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));

        let modes: Vec<String> = GainMode::ALL.iter().map(|m| gain_mode_title(*m)).collect();
        let modes: Vec<&str> = modes.iter().map(String::as_str).collect();
        let gain_mode = adw::ComboRow::builder()
            .title(tr("Microphone gain"))
            .subtitle(tr(
                "Raises the microphone level before the level meter and transcription. \
                 Automatic (Whisper Mode) lifts quiet speech on its own. Manual adds a fixed \
                 boost; a limiter keeps loud sounds from clipping. Louder settings also raise \
                 room noise. Use Test Microphone to check the level.",
            ))
            .model(&gtk::StringList::new(&modes))
            .build();
        gain_mode.add_prefix(&gtk::Image::from_icon_name(
            "microphone-sensitivity-high-symbolic",
        ));
        // The explanation beside it would cut "Automatic (Whisper Mode)" short.
        super::show_whole_choices(&gain_mode);
        let boost = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            gain::MIN_MANUAL_GAIN_DB,
            gain::MAX_MANUAL_GAIN_DB,
            1.0,
        );
        boost.set_digits(0);
        boost.set_round_digits(0);
        boost.set_draw_value(false);
        boost.set_hexpand(true);
        boost.set_width_request(160);
        boost.set_valign(gtk::Align::Center);
        boost.update_property(&[gtk::accessible::Property::Label(&tr("Microphone boost"))]);
        // The value beside it, which screen readers hear from the slider.
        let boost_value = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            .width_chars(6)
            .xalign(1.0)
            .build();
        let boost_row = adw::ActionRow::builder()
            .title(tr("Boost"))
            .visible(false)
            .build();
        boost_row.add_suffix(&boost);
        boost_row.add_suffix(&boost_value);

        // Green bars as on macOS; screen readers get a meter with the level.
        let level = LevelBars::new();
        level.set_content_width(waveform::WIDTH as i32);
        level.set_content_height(waveform::MAX_HEIGHT as i32);
        level.set_valign(gtk::Align::Center);
        level.add_css_class("success");
        level.update_property(&[
            gtk::accessible::Property::Label(&tr("Microphone level")),
            gtk::accessible::Property::ValueMin(0.0),
            gtk::accessible::Property::ValueMax(100.0),
            gtk::accessible::Property::ValueNow(0.0),
        ]);
        let level_row = adw::ActionRow::builder()
            .use_markup(false)
            .visible(false)
            .build();
        level_row.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        level_row.add_suffix(&level);
        let test = adw::ButtonRow::builder()
            .title(tr("Test Microphone"))
            .build();
        let notice = adw::ActionRow::builder()
            .use_markup(false)
            .visible(false)
            .build();
        notice.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));

        let group = adw::PreferencesGroup::builder()
            .title(tr("Microphone"))
            .build();
        group.add(&device);
        group.add(&priority);
        group.add(&add);
        group.add(&preroll);
        group.add(&bluetooth_start);
        group.add(&preroll_unavailable);
        group.add(&gain_mode);
        group.add(&boost_row);
        group.add(&level_row);
        group.add(&test);
        group.add(&notice);

        let this = Rc::new(Self {
            group,
            device,
            device_names,
            device_ids: RefCell::default(),
            priority,
            priority_rows: RefCell::default(),
            add_menu,
            preroll,
            bluetooth_start,
            preroll_unavailable,
            gain_mode,
            boost_row,
            boost,
            boost_value,
            level_row,
            level,
            tick: RefCell::default(),
            test,
            notice,
            shown: RefCell::default(),
            showing: Cell::new(false),
            on_edit: RefCell::default(),
            on_test: RefCell::default(),
            on_gain: RefCell::default(),
        });

        let actions = gio::SimpleActionGroup::new();
        let add_action = gio::SimpleAction::new("add", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(&this);
        add_action.connect_activate(move |_, parameter| {
            if let Some(this) = weak.upgrade()
                && let Some(id) = parameter.and_then(|p| p.get::<String>())
            {
                this.edit(Edit::Add(id));
            }
        });
        actions.add_action(&add_action);
        this.group.insert_action_group("microphone", Some(&actions));

        let weak = Rc::downgrade(&this);
        this.device.connect_selected_notify(move |row| {
            if let Some(this) = weak.upgrade()
                && !this.showing.get()
            {
                let index = row.selected() as usize;
                let id = index
                    .checked_sub(1)
                    .and_then(|i| this.device_ids.borrow().get(i).cloned());
                this.edit(Edit::Choose(id));
            }
        });
        let weak = Rc::downgrade(&this);
        this.gain_mode.connect_selected_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.gain_changed(false);
            }
        });
        let weak = Rc::downgrade(&this);
        this.boost.connect_value_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.gain_changed(true);
            }
        });
        let weak = Rc::downgrade(&this);
        this.test.connect_activated(move |_| {
            if let Some(this) = weak.upgrade()
                && let Some(test) = this.on_test.borrow().as_ref()
            {
                test();
            }
        });
        this.show(&Priority::default());
        this
    }

    /// `edit` gets every change the user makes to the input device and the list.
    pub fn connect_edit(&self, edit: impl Fn(Edit) + 'static) {
        *self.on_edit.borrow_mut() = Some(Box::new(edit));
    }

    /// `test` gets each press of "Test Microphone" or "Stop Preview".
    pub fn connect_test(&self, test: impl Fn() + 'static) {
        *self.on_test.borrow_mut() = Some(Box::new(test));
    }

    /// `gain` gets each change of the microphone gain.
    pub fn connect_gain(&self, gain: impl Fn(GainSetting) + 'static) {
        *self.on_gain.borrow_mut() = Some(Box::new(gain));
    }

    /// Shows the microphone gain; the slider only for "Manual".
    pub fn show_gain(&self, setting: GainSetting) {
        self.showing.set(true);
        let index = GainMode::ALL
            .iter()
            .position(|m| *m == setting.mode)
            .unwrap_or_default();
        self.gain_mode.set_selected(index as u32);
        self.boost.set_value(setting.manual_gain_db());
        self.show_boost(setting);
        self.showing.set(false);
    }

    fn show_boost(&self, setting: GainSetting) {
        let text = gain::gain_db_text(setting.manual_gain_db());
        self.boost_value.set_label(&text);
        self.boost
            .update_property(&[gtk::accessible::Property::ValueText(&text)]);
        self.boost_row.set_visible(setting.mode == GainMode::Manual);
    }

    /// The gain as the user set it; `slider` when the change is the boost's.
    fn gain(&self, slider: bool) -> GainSetting {
        let mode = GainMode::ALL
            .get(self.gain_mode.selected() as usize)
            .copied()
            .unwrap_or_default();
        GainSetting::new(mode, boost_db(self.boost.value(), slider))
    }

    fn gain_changed(&self, slider: bool) {
        if self.showing.get() {
            return;
        }
        let setting = self.gain(slider);
        self.show_boost(setting);
        if let Some(changed) = self.on_gain.borrow().as_ref() {
            changed(setting);
        }
    }

    /// Offers "Faster Bluetooth start" in place of "Start speaking right
    /// away" while dictations record from a Bluetooth headset.
    pub fn show_bluetooth(&self, bluetooth: bool) {
        self.preroll.set_visible(!bluetooth);
        self.bluetooth_start.set_visible(bluetooth);
    }

    /// Says below the switches that they do nothing, while the screen lock
    /// is not known, also while they are off, so that this is clear before
    /// turning one on.
    pub fn show_preroll_unavailable(&self, unavailable: bool) {
        self.preroll_unavailable.set_visible(unavailable);
    }

    /// `hidden` runs when the group leaves the screen, with its page or the
    /// window.
    pub fn connect_hidden(&self, hidden: impl Fn() + 'static) {
        self.group.connect_unmap(move |_| hidden());
    }

    fn edit(&self, edit: Edit) {
        if let Some(changed) = self.on_edit.borrow().as_ref() {
            changed(edit);
        }
    }

    /// Shows the input device, the list and the microphones that can be added.
    pub fn show(self: &Rc<Self>, priority: &Priority) {
        self.showing.set(true);
        let inputs = &priority.connected().inputs;
        let same = self.shown.borrow().as_ref().is_some_and(|shown| {
            shown.entries() == priority.entries() && shown.connected().inputs == *inputs
        });
        if !same {
            *self.shown.borrow_mut() = Some(priority.clone());
            self.show_lists(priority);
        }
        // Also when nothing changed, after a choice that did not apply.
        let selected = priority
            .active()
            .and_then(|active| inputs.iter().position(|m| m.id == active.id))
            .map_or(0, |index| index + 1);
        self.device.set_selected(selected as u32);
        self.showing.set(false);
    }

    /// The picker's microphones, the list's rows and the menu that adds one.
    fn show_lists(self: &Rc<Self>, priority: &Priority) {
        let inputs = &priority.connected().inputs;
        let names: Vec<&str> = inputs.iter().map(|m| m.name.as_str()).collect();
        self.device_names
            .splice(1, self.device_names.n_items() - 1, &names);
        *self.device_ids.borrow_mut() = inputs.iter().map(|m| m.id.clone()).collect();

        for row in self.priority_rows.take() {
            self.priority.remove(&row);
        }
        let entries = priority.entries();
        let rows = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let row = self.priority_row(&entry.id, &entry.name, index, entries.len());
                if !priority.is_connected(entry) {
                    // In orange, as on macOS.
                    row.set_subtitle(&tr("Disconnected"));
                    row.add_css_class("tw-disconnected");
                }
                self.priority.add_row(&row);
                row
            })
            .collect();
        *self.priority_rows.borrow_mut() = rows;
        self.priority.set_visible(priority.shows_list());

        self.add_menu.remove_all();
        let candidates = priority.candidates();
        if candidates.is_empty() {
            // An item without an action shows greyed out.
            self.add_menu
                .append(Some(&tr("No more microphones")), Some("microphone.none"));
        }
        for microphone in candidates {
            // Menus read an underscore as the mark of a mnemonic.
            let item = gio::MenuItem::new(Some(&microphone.name.replace('_', "__")), None);
            item.set_action_and_target_value(
                Some("microphone.add"),
                Some(&microphone.id.to_variant()),
            );
            self.add_menu.append_item(&item);
        }
    }

    /// The row of an entry, with its place and the buttons that move and
    /// remove it, as in the spoken languages' list.
    fn priority_row(
        self: &Rc<Self>,
        id: &str,
        name: &str,
        index: usize,
        count: usize,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(name)
            .use_markup(false)
            .build();
        row.add_prefix(
            &gtk::Label::builder()
                .label((index + 1).to_string())
                .css_classes(["dim-label", "numeric"])
                .width_chars(2)
                .build(),
        );
        let microphone = [("microphone", name)];
        let mut buttons = Vec::new();
        if count > 1 {
            buttons.push((
                "go-up-symbolic",
                tr("Move Up"),
                tr_with("Move {microphone} up", &microphone),
                (index > 0).then(|| Edit::Move(id.to_owned(), -1)),
            ));
            buttons.push((
                "go-down-symbolic",
                tr("Move Down"),
                tr_with("Move {microphone} down", &microphone),
                (index + 1 < count).then(|| Edit::Move(id.to_owned(), 1)),
            ));
        }
        buttons.push((
            "list-remove-symbolic",
            tr("Remove microphone"),
            tr_with("Remove {microphone}", &microphone),
            Some(Edit::Remove(id.to_owned())),
        ));
        for (icon, tooltip, label, edit) in buttons {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .sensitive(edit.is_some())
                .build();
            button.add_css_class("flat");
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade()
                    && let Some(edit) = edit.clone()
                {
                    this.edit(edit);
                }
            });
            row.add_suffix(&button);
        }
        row
    }

    /// Shows the running test with the name of the microphone it hears, or
    /// that none runs.
    pub fn show_test(&self, test: Option<(&str, LevelMeter)>) {
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        let Some((name, meter)) = test else {
            self.level_row.set_visible(false);
            self.test.set_title(&tr("Test Microphone"));
            return;
        };
        self.level_row.set_title(name);
        self.level_row.set_visible(true);
        self.test.set_title(&tr("Stop Preview"));

        let heights = Rc::new(Cell::new([0.0; waveform::BAR_COUNT]));
        let drawn = Rc::clone(&heights);
        self.level.set_draw_func(move |area, cr, _, height| {
            waveform::draw_bars(cr, f64::from(height), &drawn.get(), &area.color());
        });
        let model = RefCell::new(BarModel::new());
        let announced = Cell::new(None::<i64>);
        let tick = self.level.add_tick_callback(move |area, clock| {
            let now = clock.frame_time();
            let level = f64::from(meter.level());
            let animate = area.settings().is_gtk_enable_animations();
            let seconds = now as f64 / 1_000_000.0;
            heights.set(model.borrow_mut().advance(seconds, level, false, animate));
            area.queue_draw();
            let due = announced
                .get()
                .is_none_or(|last| now - last >= LEVEL_ANNOUNCEMENT.as_micros() as i64);
            if due {
                announced.set(Some(now));
                area.update_property(&[gtk::accessible::Property::ValueNow(
                    (level * 100.0).round(),
                )]);
            }
            glib::ControlFlow::Continue
        });
        self.tick.replace(Some(tick));
    }

    /// Names the microphone the running test hears, such as a new default.
    pub fn rename_test(&self, name: &str) {
        self.level_row.set_title(name);
    }

    /// The test cannot start while a dictation records.
    pub fn set_test_sensitive(&self, sensitive: bool) {
        self.test.set_sensitive(sensitive);
    }

    /// Shows a notice below the test, or none.
    pub fn show_notice(&self, notice: Option<(&str, Notice)>) {
        self.notice.set_visible(notice.is_some());
        let Some((text, kind)) = notice else {
            return;
        };
        self.notice.set_title(text);
        let (shown, hidden) = match kind {
            Notice::Warning => ("warning", "error"),
            Notice::Error => ("error", "warning"),
        };
        self.notice.remove_css_class(hidden);
        self.notice.add_css_class(shown);
    }
}

/// The boost to save: the slider's value in whole decibels once the user
/// moves it, as on macOS, and otherwise the saved one, which another change
/// keeps as it is.
fn boost_db(value: f64, slider: bool) -> f64 {
    if slider { value.round() } else { value }
}

/// What the gain picker calls a mode, as on macOS.
fn gain_mode_title(mode: GainMode) -> String {
    match mode {
        GainMode::Off => tr("Off"),
        GainMode::Automatic => tr("Automatic (Whisper Mode)"),
        GainMode::Manual => tr("Manual"),
    }
}

/// The level as bars that screen readers read as a meter with its value,
/// which GTK offers them only for a widget with a range.
mod level {
    use gtk::glib;
    use gtk::subclass::prelude::*;

    mod imp {
        use super::*;

        #[derive(Default)]
        pub struct LevelBars;

        #[glib::object_subclass]
        impl ObjectSubclass for LevelBars {
            const NAME: &'static str = "TwLevelBars";
            type Type = super::LevelBars;
            type ParentType = gtk::DrawingArea;
            type Interfaces = (gtk::AccessibleRange,);
        }

        impl ObjectImpl for LevelBars {}
        impl WidgetImpl for LevelBars {}
        impl DrawingAreaImpl for LevelBars {}
        impl AccessibleImpl for LevelBars {}
        impl AccessibleRangeImpl for LevelBars {}
    }

    glib::wrapper! {
        pub struct LevelBars(ObjectSubclass<imp::LevelBars>)
            @extends gtk::DrawingArea, gtk::Widget,
            @implements gtk::Accessible, gtk::AccessibleRange, gtk::Buildable, gtk::ConstraintTarget;
    }

    impl LevelBars {
        pub fn new() -> Self {
            glib::Object::builder()
                .property("accessible-role", gtk::AccessibleRole::Meter)
                .build()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_slider_rounds_the_boost() {
        assert_eq!(boost_db(6.4, false), 6.4);
        assert_eq!(boost_db(6.4, true), 6.0);
        assert_eq!(boost_db(11.6, true), 12.0);
    }
}

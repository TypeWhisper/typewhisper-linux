//! The workflow palette, as on macOS and Windows: a shortcut of its own
//! opens a small window with the workflows that process text, and the one
//! chosen runs on the text selected in the app in front, else on the text
//! on the clipboard. Its result replaces the selection, or goes in at the
//! cursor. A workflow's hotkey for the selected text opens the palette with
//! only that workflow.
//!
//! Wayland offers the primary selection only to the window with the focus,
//! so the palette reads it once its own window has the focus; the desktop
//! gives the focus back to the app when the palette closes. No keys go to
//! the app to copy the selection: Ctrl+C would end the program that runs
//! in a terminal. The selection may be old, as Qt, Firefox and Chromium
//! keep it, so the palette always shows the start of the text.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib, pango};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::insert::{Paste, TextInserter};
use tw_workflows::{AutoEnter, Workflow};

use super::{
    App, COPIED_FEEDBACK, NOTHING_TO_PASTE_FEEDBACK, Phase, SoundEvent, appearance, feedback,
    paste, paste_target, workflows,
};
use crate::announce::Urgency;
use crate::diagnostics::error_log::Category;
use crate::shell_bridge::FocusedApp;

/// How long the palette waits for each of the primary selection and the
/// clipboard.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// How long the palette waits for the focus before it reads anyway. KWin
/// may keep the focus where it is.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long the result waits for the desktop to report the app's window
/// again after the palette closed.
const RETURN_TIMEOUT: Duration = Duration::from_secs(1);
const RETURN_POLL: Duration = Duration::from_millis(50);
/// How much of the text the preview shows.
const PREVIEW_CHARS: usize = 400;

thread_local! {
    /// The palette that shows.
    static OPEN: RefCell<Option<Rc<Palette>>> = const { RefCell::new(None) };
    /// A workflow from the palette runs.
    static RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Where the text came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Selection,
    Clipboard,
}

/// The window in front when the palette opened, which gets the result.
struct Origin {
    window: FocusedApp,
    destination: workflows::Destination,
}

/// The palette's shortcut: opens the palette with every workflow that
/// processes text, or closes the palette that shows. During a dictation,
/// or while a workflow from the palette runs, it does nothing, as on macOS.
pub(super) fn toggle(app: &Rc<App>) {
    if close() || !idle(app) {
        return;
    }
    let candidates: Vec<Workflow> = app
        .workflows
        .borrow()
        .all()
        .iter()
        .filter(|w| w.is_enabled && workflows::processes_text(w))
        .cloned()
        .collect();
    if candidates.is_empty() {
        app.indicator_feedback(
            "error",
            &tr("No workflow can process text yet. Create one on Workflows."),
            NOTHING_TO_PASTE_FEEDBACK,
        );
        return;
    }
    open(app, candidates);
}

/// The hotkey of the workflow `id` for the selected text: opens the palette
/// with only that workflow, or closes the palette that shows.
pub(super) fn open_for_workflow(app: &Rc<App>, id: &str) {
    if close() || !idle(app) {
        return;
    }
    let found = app.workflows.borrow().get(id).cloned();
    let Some(workflow) = found.filter(workflows::processes_text) else {
        return;
    };
    if !workflow.is_enabled {
        app.indicator_feedback(
            "error",
            &tr_with(
                "The workflow “{name}” is turned off.",
                &[("name", &workflow.name)],
            ),
            NOTHING_TO_PASTE_FEEDBACK,
        );
        return;
    }
    open(app, vec![workflow]);
}

/// No dictation runs, no text goes in, and no workflow from the palette
/// runs.
fn idle(app: &App) -> bool {
    let state = app.state.borrow();
    may_run(state.phase, state.busy, RUNNING.get())
}

fn may_run(phase: Phase, busy: bool, running: bool) -> bool {
    phase == Phase::Idle && !busy && !running
}

/// The dictation's phase changed. A recording that begins closes the
/// palette, so that no workflow from it runs alongside the dictation.
pub(super) fn refresh(app: &App) {
    if app.state.borrow().phase != Phase::Idle {
        close();
    }
}

/// Closes the palette that shows. False when none shows.
fn close() -> bool {
    let Some(palette) = OPEN.take() else {
        return false;
    };
    palette.closing.set(true);
    palette.window.close();
    true
}

/// The window the palette that shows opened over, and where text for it
/// goes. A dictation that starts while the palette shows is for that
/// window, which gets the focus back once the recording closes the palette:
/// the palette's own window is not the app in front.
pub(super) fn origin() -> Option<(FocusedApp, workflows::Destination)> {
    OPEN.with_borrow(|open| {
        open.as_ref().map(|palette| {
            (
                palette.origin.window.clone(),
                palette.origin.destination.clone(),
            )
        })
    })
}

fn open(app: &Rc<App>, candidates: Vec<Workflow>) {
    let origin = Origin {
        window: app.focused_window(),
        destination: workflows::Destination::now(app, None),
    };
    let subtitles: Vec<String> = {
        let hotkeys = app.hotkeys.borrow();
        candidates
            .iter()
            .map(|w| workflows::subtitle(&hotkeys, w))
            .collect()
    };
    let palette = Palette::new(app, candidates, &subtitles, origin);
    OPEN.set(Some(Rc::clone(&palette)));
    palette.window.present();
    if gdk::Display::default().is_some_and(|d| d.backend().is_x11()) {
        // X11 lets any window read PRIMARY.
        palette.read();
    } else {
        let waiting = Rc::downgrade(&palette);
        glib::timeout_add_local_once(FOCUS_TIMEOUT, move || {
            if let Some(palette) = waiting.upgrade() {
                palette.read();
            }
        });
    }
}

struct Palette {
    app: Rc<App>,
    window: adw::Window,
    preview: gtk::Box,
    preview_icon: gtk::Image,
    preview_title: gtk::Label,
    preview_text: gtk::Label,
    search: gtk::SearchEntry,
    list: gtk::ListBox,
    workflows: Vec<Workflow>,
    origin: Origin,
    /// The text, once read.
    text: RefCell<Option<(String, Source)>>,
    reading: Cell<bool>,
    was_active: Cell<bool>,
    /// The palette closes on purpose, so losing the focus is no reason.
    closing: Cell<bool>,
}

impl Palette {
    fn new(
        app: &Rc<App>,
        workflows: Vec<Workflow>,
        subtitles: &[String],
        origin: Origin,
    ) -> Rc<Self> {
        let preview_icon = gtk::Image::from_icon_name("edit-select-all-symbolic");
        preview_icon.add_css_class("dim-label");
        let preview_title = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["caption-heading", "dim-label"])
            .build();
        let heading = gtk::Box::builder().spacing(6).build();
        heading.append(&preview_icon);
        heading.append(&preview_title);
        let preview_text = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(pango::EllipsizeMode::End)
            .selectable(false)
            .build();
        let preview = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .visible(false)
            .build();
        preview.append(&heading);
        preview.append(&preview_text);

        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search workflows..."))
            .hexpand(true)
            .build();
        search.update_property(&[gtk::accessible::Property::Label(&tr("Search workflows"))]);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Browse)
            .css_classes(["boxed-list"])
            // One row is lower than the scrolled window can be, and the card
            // would show a strip below it.
            .valign(gtk::Align::Start)
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&tr("Workflows"))]);
        for (workflow, subtitle) in workflows.iter().zip(subtitles) {
            let row = adw::ActionRow::builder()
                .title(&workflow.name)
                .use_markup(false)
                .activatable(true)
                .build();
            // Plain text once built, see `pages::row`.
            row.set_subtitle(subtitle);
            row.add_prefix(&gtk::Image::from_icon_name(workflows::template_icon(
                workflow.template(),
            )));
            list.append(&row);
        }
        let empty = gtk::Label::builder()
            .label(tr("No matching workflows"))
            .css_classes(["dim-label"])
            .margin_top(12)
            .margin_bottom(12)
            .build();
        list.set_placeholder(Some(&empty));
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .build();

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        body.append(&preview);
        body.append(&search);
        body.append(&scrolled);

        let window = adw::Window::builder()
            .title(tr("Workflow Palette"))
            .default_width(420)
            // As high as its rows, below libadwaita's minimum of 200 pixels.
            .height_request(0)
            .resizable(false)
            .content(&body)
            .build();
        // The desktop then shows the window under the app's ID.
        window.set_application(app.ui.window.window.application().as_ref());
        search.set_key_capture_widget(Some(&window));

        let palette = Rc::new(Self {
            app: Rc::clone(app),
            window,
            preview,
            preview_icon,
            preview_title,
            preview_text,
            search,
            list,
            workflows,
            origin,
            text: RefCell::new(None),
            reading: Cell::new(false),
            was_active: Cell::new(false),
            closing: Cell::new(false),
        });
        palette.connect();
        palette.select_first();
        palette
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(glib::clone!(
            #[strong]
            weak,
            move |search| {
                let Some(palette) = weak.upgrade() else {
                    return;
                };
                let query = search.text().to_lowercase();
                let names: Vec<String> = palette
                    .workflows
                    .iter()
                    .map(|w| w.name.to_lowercase())
                    .collect();
                palette.list.set_filter_func(move |row| {
                    usize::try_from(row.index())
                        .ok()
                        .and_then(|i| names.get(i))
                        .is_some_and(|name| query.is_empty() || name.contains(&query))
                });
                palette.select_first();
            }
        ));
        self.search.connect_activate(glib::clone!(
            #[strong]
            weak,
            move |_| {
                if let Some(palette) = weak.upgrade()
                    && let Some(row) = palette.list.selected_row()
                {
                    palette.choose(row.index());
                }
            }
        ));
        self.search.connect_stop_search(|_| {
            close();
        });
        self.list.connect_row_activated(glib::clone!(
            #[strong]
            weak,
            move |_, row| {
                if let Some(palette) = weak.upgrade() {
                    palette.choose(row.index());
                }
            }
        ));
        // Up and Down move through the list while the search has the focus.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[strong]
            weak,
            move |_, key, _, _| {
                let Some(palette) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let step = match key {
                    gdk::Key::Down | gdk::Key::KP_Down => 1,
                    gdk::Key::Up | gdk::Key::KP_Up => -1,
                    gdk::Key::Escape => {
                        close();
                        return glib::Propagation::Stop;
                    }
                    _ => return glib::Propagation::Proceed,
                };
                palette.move_selection(step);
                glib::Propagation::Stop
            }
        ));
        self.window.add_controller(keys);
        self.window.connect_is_active_notify(glib::clone!(
            #[strong]
            weak,
            move |window| {
                let Some(palette) = weak.upgrade() else {
                    return;
                };
                if window.is_active() {
                    palette.was_active.set(true);
                    palette.read();
                } else if palette.was_active.get() && !palette.closing.get() {
                    // As on macOS, the palette goes when the user goes
                    // elsewhere.
                    close();
                }
            }
        ));
        self.window.connect_close_request(glib::clone!(
            #[strong]
            weak,
            move |_| {
                // Closed by the desktop, such as with Alt+F4.
                if let Some(palette) = weak.upgrade() {
                    palette.closing.set(true);
                    OPEN.with_borrow_mut(|open| {
                        if open.as_ref().is_some_and(|o| Rc::ptr_eq(o, &palette)) {
                            *open = None;
                        }
                    });
                }
                glib::Propagation::Proceed
            }
        ));
    }

    /// The rows the search leaves, in order.
    fn shown_rows(&self) -> Vec<gtk::ListBoxRow> {
        let mut rows = Vec::new();
        let mut index = 0;
        while let Some(row) = self.list.row_at_index(index) {
            if row.is_child_visible() {
                rows.push(row);
            }
            index += 1;
        }
        rows
    }

    fn select_first(&self) {
        let first = self.shown_rows().into_iter().next();
        self.list.select_row(first.as_ref());
    }

    fn move_selection(&self, step: i32) {
        let rows = self.shown_rows();
        if rows.is_empty() {
            return;
        }
        let current = self
            .list
            .selected_row()
            .and_then(|selected| rows.iter().position(|row| *row == selected));
        let next = match (current, step) {
            (None, _) => 0,
            (Some(i), 1) => (i + 1).min(rows.len() - 1),
            (Some(i), _) => i.saturating_sub(1),
        };
        self.list.select_row(Some(&rows[next]));
        // Enter activates the row with the focus, once the list has it.
        if self.list.focus_child().is_some() {
            rows[next].grab_focus();
        }
    }

    /// Reads the primary selection and the clipboard, once.
    fn read(self: &Rc<Self>) {
        if self.reading.replace(true) {
            return;
        }
        let palette = Rc::clone(self);
        glib::spawn_future_local(async move {
            let display = WidgetExt::display(&palette.window);
            let selection = read_text(&display.primary_clipboard()).await;
            let clipboard = read_text(&display.clipboard()).await;
            let text = pick(selection, clipboard);
            if palette.closing.get() {
                return;
            }
            let Some((text, source)) = text else {
                close();
                // As on macOS, once: in the indicator, in the Error Log and
                // with one sound.
                palette.app.dictation_failed(
                    &tr("Please select or copy some text first."),
                    Category::Prompt,
                );
                return;
            };
            palette.show_preview(&text, source);
            palette.text.replace(Some((text, source)));
        });
    }

    fn show_preview(&self, text: &str, source: Source) {
        let (icon, title) = match source {
            Source::Selection => ("edit-select-all-symbolic", tr("Selected text")),
            Source::Clipboard => ("edit-paste-symbolic", tr("Text from the clipboard")),
        };
        let start = preview(text);
        self.preview_icon.set_icon_name(Some(icon));
        self.preview_title.set_label(&title);
        self.preview_text.set_label(&start);
        self.preview.set_visible(true);
        // The search has the focus, so a screen reader would not say it.
        self.app.announce_in(
            &self.window,
            &tr_with("{source}: {text}", &[("source", &title), ("text", &start)]),
            Urgency::Normal,
        );
    }

    /// The row at `index` was chosen: its workflow runs on the text. Before
    /// the text is read and shown, Return does nothing, so that no text goes
    /// to a language model unseen.
    fn choose(self: &Rc<Self>, index: i32) {
        if self.text.borrow().is_none() {
            return;
        }
        let Some(chosen) = usize::try_from(index)
            .ok()
            .and_then(|i| self.workflows.get(i))
        else {
            return;
        };
        self.run(chosen);
    }

    fn run(self: &Rc<Self>, chosen: &Workflow) {
        // A dictation or another text may have started since the palette
        // opened.
        if !idle(&self.app) {
            close();
            return;
        }
        // The workflow as it is now: the local API may have turned it off.
        let found = self.app.workflows.borrow().get(&chosen.id).cloned();
        let workflow = match found {
            Some(workflow) if workflow.is_enabled && workflows::processes_text(&workflow) => {
                workflow
            }
            found => {
                close();
                let why = if found.is_some_and(|w| !w.is_enabled) {
                    n_("The workflow “{name}” is turned off.")
                } else {
                    // Deleted, or changed so that it processes no text.
                    n_("The workflow “{name}” can no longer process text.")
                };
                self.app.indicator_feedback(
                    "error",
                    &tr_with(why, &[("name", &chosen.name)]),
                    NOTHING_TO_PASTE_FEEDBACK,
                );
                return;
            }
        };
        // Without the portals the result could go nowhere, so the language
        // model is not asked.
        let Some(inserter) = self.app.state.borrow().inserter.clone() else {
            close();
            self.app.dictation_failed(
                &tr("No connection to the desktop portals."),
                Category::Insertion,
            );
            return;
        };
        let Some((text, source)) = self.text.take() else {
            return;
        };
        close();
        // From now on, in this turn of the main loop already, no dictation
        // starts and the palette does not open again.
        RUNNING.set(true);
        self.app.state.borrow_mut().busy = true;
        self.app.refresh_picker_sensitivity();
        self.app.refresh_status_menu();
        self.app.show_step(&format!("{}…", workflow.name));
        let app = Rc::clone(&self.app);
        let origin = Origin {
            window: self.origin.window.clone(),
            destination: self.origin.destination.clone(),
        };
        glib::spawn_future_local(run(app, workflow, text, source, origin, inserter));
    }
}

/// The text the palette works on: the selection, else the clipboard's. A
/// selection that is the clipboard's text counts as the clipboard's, since
/// Plasma's clipboard history puts its latest entry into the selection once
/// nothing is selected.
fn pick(selection: Option<String>, clipboard: Option<String>) -> Option<(String, Source)> {
    match (selection, clipboard) {
        (Some(selection), Some(clipboard)) if selection == clipboard => {
            Some((clipboard, Source::Clipboard))
        }
        (Some(selection), _) => Some((selection, Source::Selection)),
        (None, clipboard) => clipboard.map(|text| (text, Source::Clipboard)),
    }
}

/// The text of `clipboard`, if it has any that is not blank.
async fn read_text(clipboard: &gdk::Clipboard) -> Option<String> {
    let read = clipboard.read_text_future();
    let text = match glib::future_with_timeout(READ_TIMEOUT, read).await {
        Ok(Ok(Some(text))) => text.to_string(),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// The start of `text` on one line, for the preview.
fn preview(text: &str) -> String {
    let start: String = text.chars().take(PREVIEW_CHARS).collect();
    start.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Runs `workflow` on `text` and puts the result back where the text was.
/// [`Palette::run`] has marked the app busy.
async fn run(
    app: Rc<App>,
    workflow: Workflow,
    text: String,
    source: Source,
    origin: Origin,
    inserter: Rc<TextInserter>,
) {
    let wanted: super::language_model::Wanted = Rc::new(|| true);
    let result =
        workflows::run_on_selection(&app, &workflow, &text, &origin.destination, wanted).await;
    let outcome = match result {
        Ok(result) if result.trim().is_empty() => Err((
            match source {
                Source::Selection => {
                    tr("The workflow returned no text. Your selected text was not changed.")
                }
                Source::Clipboard => tr("The workflow returned no text."),
            },
            Category::Prompt,
        )),
        Ok(result) => {
            let then_enter = workflow.output.auto_enter_mode() == AutoEnter::Always;
            deliver(&app, &result, then_enter, &origin, &inserter).await
        }
        Err(error) => {
            eprintln!(
                "typewhisper: the workflow “{}” failed in the palette: {error}",
                workflow.name
            );
            Err((
                match source {
                    Source::Selection => tr_with(
                        "Processing failed. Your selected text was not changed. {reason}",
                        &[("reason", &error.why)],
                    ),
                    Source::Clipboard => {
                        tr_with("Processing failed. {reason}", &[("reason", &error.why)])
                    }
                },
                Category::Prompt,
            ))
        }
    };
    app.state.borrow_mut().busy = false;
    RUNNING.set(false);
    app.refresh_picker_sensitivity();
    app.refresh_status_menu();
    match outcome {
        Ok(Delivered::Inserted) => {
            app.indicator_feedback(
                "inserting",
                &tr("Inserted"),
                appearance::result_duration(&app),
            );
            feedback::play(&app, SoundEvent::TranscriptionSuccess);
        }
        Ok(Delivered::Copied) => {
            app.indicator_feedback("copied", &tr("Copied to clipboard"), COPIED_FEEDBACK);
            feedback::play(&app, SoundEvent::TranscriptionSuccess);
        }
        Err((message, category)) => app.dictation_failed(&message, category),
    }
}

enum Delivered {
    Inserted,
    Copied,
}

/// Pastes `result` into the window the palette opened over, as written and
/// whatever "After recording" says, as on macOS and Windows. A selection
/// that is still there is replaced. When another window has the focus by
/// now, or gets it while the desktop asks for access, the result goes to
/// the clipboard instead, as on Windows.
async fn deliver(
    app: &Rc<App>,
    result: &str,
    then_enter: bool,
    origin: &Origin,
    inserter: &Rc<TextInserter>,
) -> Result<Delivered, (String, Category)> {
    if back_at_origin(app, &origin.window).await {
        let target = paste_target(app).await;
        // Asked again right before the paste keys, after the desktop's
        // approval, which may have waited for the user.
        let still_there =
            async || at_origin(app, &origin.window) || back_at_origin(app, &origin.window).await;
        let pasted = paste(app, result, true, then_enter, inserter, target, still_there).await;
        match pasted.map_err(|error| (error, Category::Insertion))? {
            Paste::Sent => return Ok(Delivered::Inserted),
            Paste::Withheld => {}
        }
    }
    let copied = inserter.copy(result).await;
    // The portal may have asked for access.
    app.refresh_typing_row();
    copied
        .map(|()| Delivered::Copied)
        .map_err(|error| (error.to_string(), Category::Insertion))
}

/// Whether the window the palette opened over has the focus again. The
/// desktop reports the window that gets it after the palette closed with a
/// moment's delay. Without reports, as on X11, the paste goes where the
/// focus is.
pub(super) async fn back_at_origin(app: &App, origin: &FocusedApp) -> bool {
    let mut waited = Duration::ZERO;
    while waited < RETURN_TIMEOUT {
        // The palette's window may still have the focus.
        glib::timeout_future(RETURN_POLL).await;
        waited += RETURN_POLL;
        if at_origin(app, origin) {
            return true;
        }
    }
    false
}

/// Whether the window the palette opened over has the focus, as far as the
/// desktop reports it.
fn at_origin(app: &App, origin: &FocusedApp) -> bool {
    !app.ui.window.window.is_active() && same_window(&app.focused_window(), origin)
}

fn same_window(now: &FocusedApp, origin: &FocusedApp) -> bool {
    match (&now.window_id, &origin.window_id) {
        (Some(now), Some(origin)) => now == origin,
        _ => now.app_id == origin.app_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app_id: &str, id: Option<&str>) -> FocusedApp {
        FocusedApp {
            app_id: app_id.into(),
            title: String::new(),
            window_id: id.map(str::to_owned),
        }
    }

    #[test]
    fn the_preview_shows_the_start_on_one_line() {
        assert_eq!(
            preview("  Dear Sam,\n\n  thanks\tfor it. "),
            "Dear Sam, thanks for it."
        );
        let long = "word ".repeat(200);
        assert!(preview(&long).chars().count() <= PREVIEW_CHARS);
    }

    #[test]
    fn the_result_goes_back_only_to_the_same_window() {
        let origin = window("org.gnome.TextEditor.desktop", Some("12"));
        assert!(same_window(
            &window("org.gnome.TextEditor.desktop", Some("12")),
            &origin
        ));
        // Another window of the same app.
        assert!(!same_window(
            &window("org.gnome.TextEditor.desktop", Some("13")),
            &origin
        ));
        // A report without the window's ID, from an old extension.
        assert!(same_window(
            &window("org.gnome.TextEditor.desktop", None),
            &origin
        ));
        assert!(!same_window(
            &window("org.gnome.Ptyxis.desktop", None),
            &origin
        ));
        // No reports at all, as on X11.
        assert!(same_window(&FocusedApp::default(), &FocusedApp::default()));
    }

    #[test]
    fn a_workflow_from_the_palette_runs_only_while_the_app_is_idle() {
        assert!(may_run(Phase::Idle, false, false));
        // A dictation began while the palette showed.
        assert!(!may_run(Phase::Recording, false, false));
        assert!(!may_run(Phase::Transcribing, false, false));
        // Other text goes in, or another workflow from the palette runs.
        assert!(!may_run(Phase::Idle, true, false));
        assert!(!may_run(Phase::Idle, false, true));
    }

    #[test]
    fn the_selection_comes_first_unless_it_is_the_clipboards_text() {
        let text = |s: &str| Some(s.to_owned());
        assert_eq!(
            pick(text("selected"), text("copied")),
            Some(("selected".to_owned(), Source::Selection))
        );
        assert_eq!(
            pick(text("selected"), None),
            Some(("selected".to_owned(), Source::Selection))
        );
        // What Plasma's clipboard history puts into an empty selection.
        assert_eq!(
            pick(text("copied"), text("copied")),
            Some(("copied".to_owned(), Source::Clipboard))
        );
        assert_eq!(
            pick(None, text("copied")),
            Some(("copied".to_owned(), Source::Clipboard))
        );
        assert_eq!(pick(None, None), None);
    }
}

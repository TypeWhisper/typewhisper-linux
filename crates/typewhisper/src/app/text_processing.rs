//! What happens to a dictation's text before it is pasted: the number
//! settings and the punctuation of short phrases on Dictation, and Spoken
//! Punctuation on Advanced, which holds a strategy for each engine, model and
//! language, as on macOS.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::tr_with;
use tw_platform::settings;

use super::{App, LanguageSelection, bind_setting};
use crate::languages;
use crate::pages::advanced::{
    self, PunctuationMissing, PunctuationView, TEST_FALLBACK, TEST_NATIVE,
};
use crate::postprocessing::punctuation::profiles::{
    Profiles, Resolved, Strategy, Verification, inferred_verification,
};
use crate::postprocessing::{self, Options, language_code, punctuation};

/// The engine, model and language the punctuation strategy is for: those
/// of the next dictation.
struct Selection {
    engine_id: String,
    model_id: Option<String>,
    language: String,
    /// Such as "Whisper • Base • German".
    summary: String,
}

pub(super) fn start(app: &Rc<App>) {
    let dictation = &app.ui.dictation;
    bind_setting(
        app,
        &dictation.number_normalization,
        settings::NUMBER_NORMALIZATION,
        true,
    );
    bind_setting(
        app,
        &dictation.short_phrase_punctuation,
        settings::SHORT_PHRASE_PUNCTUATION,
        true,
    );
    dictation.show_number_minimum(postprocessing::minimum_number(&app.settings.borrow()));
    dictation
        .number_minimum
        .connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |_| {
                let minimum = app.ui.dictation.number_minimum();
                let saved = app
                    .settings
                    .borrow_mut()
                    .set_integer(settings::NUMBER_NORMALIZATION_MINIMUM, minimum as i64);
                show_save_error(&app, saved);
            }
        ));

    let advanced = &app.ui.advanced;
    advanced
        .punctuation_strategy
        .connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |_| {
                let strategy = app.ui.advanced.punctuation_strategy();
                choose_strategy(&app, strategy, None);
            }
        ));
    advanced.punctuation_test.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| test_punctuation(&app)
    ));
    refresh(app);
}

/// The settings of the steps, as they are now.
pub(super) fn options(app: &App) -> Options {
    Options {
        native_punctuation: app.testing_punctuation.get(),
        ..Options::load(&app.settings.borrow())
    }
}

/// Shows the strategy for the engine, model and language in use.
pub(super) fn refresh(app: &App) {
    let view = selection(app).map(|selection| {
        let resolved = resolve(app, &selection);
        (selection, resolved)
    });
    let advanced = &app.ui.advanced;
    match &view {
        Ok((selection, Some(resolved))) => advanced.show_punctuation(Ok(PunctuationView {
            summary: &selection.summary,
            strategy: resolved.strategy,
            verification: resolved.profile.verification,
        })),
        Ok((_, None)) => advanced.show_punctuation(Err(PunctuationMissing::Profile)),
        Err(note) => advanced.show_punctuation(Err(*note)),
    }
}

/// The engine, model and language in use, as the macOS settings take them.
fn selection(app: &App) -> Result<Selection, PunctuationMissing> {
    let language = language(&app.language_selection(), app.translates())?;
    let engine = app.engine().ok_or(PunctuationMissing::Engine)?;
    // Until the engine runs, its model is not known.
    let model = app.current_model().ok_or(PunctuationMissing::Profile)?;
    let several = app.setup.borrow().models().len() > 1;
    let mut parts = vec![engine.manifest.name.clone()];
    if several {
        parts.push(model.label());
    }
    parts.push(languages::name(&language));
    Ok(Selection {
        engine_id: engine.manifest.id.clone(),
        model_id: Some(model.id.clone()),
        language,
        summary: parts.join(" • "),
    })
}

/// The language whose strategy the dictation's text follows: only a single
/// spoken language has one to choose. A translation is in English whatever
/// was spoken, so English counts then, as in `postprocessing`. The macOS app
/// shows the spoken language and also uses its rules for a translation.
fn language(selection: &LanguageSelection, translates: bool) -> Result<String, PunctuationMissing> {
    if translates {
        return Ok("en".to_owned());
    }
    let LanguageSelection::Exact(code) = selection else {
        return Err(PunctuationMissing::Language);
    };
    language_code(code).ok_or(PunctuationMissing::Language)
}

fn profiles(app: &App) -> Profiles {
    Profiles::from_value(app.settings.borrow().value(settings::PUNCTUATION_PROFILES))
}

fn resolve(app: &App, selection: &Selection) -> Option<Resolved> {
    profiles(app).resolve(
        Some(&selection.engine_id),
        selection.model_id.as_deref(),
        Some(&selection.language),
        None,
    )
}

/// Saves the strategy the user chose for the engine, model and language in
/// use. A choice from the test says how the engine did; a choice in the
/// picker counts as Native works or Fallback needed, as on macOS.
fn choose_strategy(app: &App, strategy: Strategy, tested: Option<Verification>) {
    let Ok(selection) = selection(app) else {
        return;
    };
    let Some(resolved) = resolve(app, &selection) else {
        return;
    };
    // Showing the saved strategy selects it in the picker too.
    if tested.is_none() && strategy == resolved.strategy {
        return;
    }
    let verification =
        tested.unwrap_or_else(|| inferred_verification(strategy, resolved.profile.verification));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mut profiles = profiles(app);
    profiles.save_user_override(
        &selection.engine_id,
        selection.model_id.as_deref(),
        &selection.language,
        resolved.profile.default_strategy,
        strategy,
        Some(verification),
        tested.is_some() || strategy != Strategy::Automatic,
        now,
    );
    let saved = app
        .settings
        .borrow_mut()
        .set_values(vec![(settings::PUNCTUATION_PROFILES, profiles.to_value())]);
    show_save_error(app, saved);
    refresh(app);
}

/// The phrases to test the engine with. Native Works and Use Fallback save
/// the strategy; Keep Automatic changes nothing, as on macOS. While the
/// dialog is open, dictations keep the engine's punctuation, so that the
/// fallback of Automatic cannot pass the test for the engine.
fn test_punctuation(app: &Rc<App>) {
    let Ok(selection) = selection(app) else {
        return;
    };
    let dialog = advanced::punctuation_test(
        &selection.summary,
        punctuation::scenarios(&selection.language),
    );
    dialog.connect_response(
        None,
        glib::clone!(
            #[weak]
            app,
            move |_, response| match response {
                TEST_NATIVE => choose_strategy(
                    &app,
                    Strategy::NativeOnly,
                    Some(Verification::UserVerifiedGood)
                ),
                TEST_FALLBACK => choose_strategy(
                    &app,
                    Strategy::FallbackOnly,
                    Some(Verification::UserVerifiedBad)
                ),
                _ => {}
            }
        ),
    );
    dialog.connect_closed(glib::clone!(
        #[weak]
        app,
        move |_| app.testing_punctuation.set(false)
    ));
    app.testing_punctuation.set(true);
    dialog.present(Some(&app.ui.window.window));
}

fn show_save_error(app: &App, saved: std::io::Result<()>) {
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_translation_takes_the_english_strategy() {
        let german = LanguageSelection::Exact("de-DE".to_owned());
        assert_eq!(language(&german, false), Ok("de".to_owned()));
        assert_eq!(language(&german, true), Ok("en".to_owned()));
        // A translation is in English also where the spoken language is
        // detected or one of several.
        let hints = LanguageSelection::Hints(vec!["de".to_owned(), "fr".to_owned()]);
        for selection in [LanguageSelection::Auto, hints] {
            assert_eq!(
                language(&selection, false),
                Err(PunctuationMissing::Language)
            );
            assert_eq!(language(&selection, true), Ok("en".to_owned()));
        }
    }
}

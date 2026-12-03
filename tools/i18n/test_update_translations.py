"""Tests for update-translations.py: reading Rust literals and PO files."""
import importlib.util
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "update_translations", Path(__file__).with_name("update-translations.py")
)
update = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(update)


def literal(source):
    """Reads the literal in `source`, which starts with its opening quote."""
    return update.rust_string(source, 1)


class RustStringTest(unittest.TestCase):
    def test_line_continuation_drops_the_indentation(self):
        self.assertEqual(literal('"one \\\n         two"'), "one two")

    def test_escapes(self):
        self.assertEqual(literal('"a \\"b\\" c\\n\\u{2026}"'), 'a "b" c\n…')


class PoFileTest(unittest.TestCase):
    def test_rendered_catalog_reads_back(self):
        texts = {'Say "hi"\n': ["a.rs"], "Remove {app}": ["b.rs"], "Untranslated": ["b.rs"]}
        translations = {'Say "hi"\n': '„Hallo“\n', "Remove {app}": "{app} entfernen"}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "de.po"
            path.write_text(update.render(texts, translations, "de"), encoding="utf-8")
            self.assertEqual(update.read_po(path), translations)

    def test_fuzzy_entries_count_as_missing(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "de.po"
            path.write_text('#, fuzzy\nmsgid "Done"\nmsgstr "Fertig"\n', encoding="utf-8")
            self.assertEqual(update.read_po(path), {})


class PluralTest(unittest.TestCase):
    SOURCE = """
        let words = tr_plural(
            "Transcription complete, {count} word",
            "Transcription complete, {count} words",
            count,
            &[("count", &count.to_string())],
        );
        let done = tr("Done");
    """

    def test_reads_both_texts_of_tr_plural(self):
        texts, plurals = {}, {}
        update.texts_in(self.SOURCE, "a.rs", texts, plurals)
        self.assertEqual(list(texts), ["Transcription complete, {count} word", "Done"])
        self.assertEqual(
            plurals,
            {"Transcription complete, {count} word": "Transcription complete, {count} words"},
        )

    def test_rendered_plurals_read_back(self):
        texts = {"{count} file": ["a.rs"], "Done": ["a.rs"]}
        plurals = {"{count} file": "{count} files"}
        cases = {
            "de": {"{count} file": ["{count} Datei", "{count} Dateien"], "Done": "Fertig"},
            "ja": {"{count} file": ["{count}件のファイル"], "Done": "完了"},
        }
        for language, translations in cases.items():
            with tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / f"{language}.po"
                content = update.render(texts, translations, language, plurals)
                path.write_text(content, encoding="utf-8")
                self.assertIn('msgid_plural "{count} files"\n', content)
                self.assertIn("Plural-Forms: " + update.PLURAL_FORMS[language], content)
                self.assertEqual(update.read_po(path), translations)

    def test_an_untranslated_plural_has_a_form_each(self):
        content = update.render({"{count} file": ["a.rs"]}, {}, "de", {"{count} file": "{count} files"})
        self.assertIn('msgstr[0] ""\nmsgstr[1] ""\n', content)
        self.assertNotIn("msgstr[2]", content)

    def test_a_plural_needs_each_form_of_the_language(self):
        plurals = {"{count} file": "{count} files"}
        self.assertTrue(update.fits("{count} file", ["a", "b"], plurals, "de"))
        self.assertFalse(update.fits("{count} file", ["a"], plurals, "de"))
        self.assertTrue(update.fits("{count} file", ["a"], plurals, "ja"))
        # A text that became plural needs a translation of each form again.
        self.assertFalse(update.fits("{count} file", "{count} Datei", plurals, "de"))
        self.assertFalse(update.fits("Done", ["Fertig"], plurals, "de"))

    def test_a_partly_translated_plural_counts_as_missing(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "de.po"
            path.write_text(
                'msgid "{n} file"\nmsgid_plural "{n} files"\nmsgstr[0] "{n} Datei"\nmsgstr[1] ""\n',
                encoding="utf-8",
            )
            self.assertEqual(update.read_po(path), {})

    def test_each_form_keeps_the_placeholders(self):
        self.assertEqual(
            update.placeholder_problems("{count} files", ["eine Datei", "{count} Dateien"]),
            ["missing {count}"],
        )


class PlaceholderTest(unittest.TestCase):
    def test_reordered_placeholders_are_fine(self):
        self.assertEqual(update.placeholder_problems("Remove {app}", "{app} entfernen"), [])

    def test_missing_placeholder(self):
        self.assertEqual(update.placeholder_problems("Press {key} to begin.", "Drücke, um loszulegen."), ["missing {key}"])

    def test_keyword_list_keeps_its_final_semicolon(self):
        self.assertEqual(update.placeholder_problems("a;b;", "x;y;"), [])
        self.assertEqual(update.placeholder_problems("a;b;", "x;y"), ["keyword list without the final ;"])

    def test_renamed_placeholder(self):
        self.assertEqual(
            update.placeholder_problems("Add “{app_id}”", "„{app}“ hinzufügen"),
            ["missing {app_id}", "unknown {app}"],
        )


if __name__ == "__main__":
    unittest.main()

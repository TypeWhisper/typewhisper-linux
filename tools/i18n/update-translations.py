#!/usr/bin/env python3
"""Update the gettext catalogs in po/ from the Rust sources.

As in the macOS app's string catalog, the English text is the message ID. The
script collects every text passed to tr(), tr_with(), tr_plural() and n_() in
crates/*/src, the titles and descriptions of the settings in
plugins/*/manifest.json, and with xgettext the translatable texts of the
desktop file and AppStream templates in packaging/, writes them to
po/typewhisper.pot and to every po/<language>.po listed in po/LINGUAS.
Translations already in a catalog are kept, texts no longer used are dropped.
xgettext needs the AppStream ITS rules, which Linux distributions install with
AppStream.

With the path to the macOS app's Localizable.xcstrings, it also fills empty
translations from the Mac's when the English texts match and neither side has
placeholders:

    tools/i18n/update-translations.py path/to/typewhisper-mac/TypeWhisper/Resources/Localizable.xcstrings

It ends by listing the texts that still need a translation. With --check it
changes nothing and exits with 1 if a catalog is out of date or a translation
is missing.
"""
import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
PO_DIR = ROOT / "po"
DOMAIN = "typewhisper"
# gettext language code -> macOS string catalog language.
MAC_LANGUAGES = {"de": "de", "es": "es", "ja": "ja", "zh_CN": "zh-Hans"}
CALL = re.compile(r'\b(tr|tr_with|tr_plural|n_)\(\s*"')
# tr_plural()'s second text, its English plural, after the first.
NEXT_TEXT = re.compile(r'"\s*,\s*"')
# The plural forms of each language, as gettext's documentation lists them.
# Each plural text has as many translations as the language has forms.
PLURAL_FORMS = {
    "de": "nplurals=2; plural=(n != 1);",
    "es": "nplurals=2; plural=(n != 1);",
    "ja": "nplurals=1; plural=0;",
    "zh_CN": "nplurals=1; plural=0;",
}
TEMPLATE_PLURAL_FORMS = "nplurals=INTEGER; plural=EXPRESSION;"
ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}
MAC_SPECIFIER = re.compile(r"%")
LINUX_PLACEHOLDER = re.compile(r"\{[a-z_]+\}")
# Templates that tools/i18n/translate-packaging.sh fills with the translations.
PACKAGING = [
    "packaging/com.typewhisper.TypeWhisper.desktop.in",
    "packaging/com.typewhisper.TypeWhisper.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Parakeet.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Whisper.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.AssemblyAI.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Cerebras.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Claude.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Cohere.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Deepgram.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.ElevenLabs.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Gemini.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Gladia.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Groq.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Mistral.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.OpenAI.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.OpenAICompatible.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.OpenRouter.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Speechmatics.metainfo.xml.in",
    "packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.XAI.metainfo.xml.in",
]


def rust_string(source, start):
    """Reads a Rust string literal whose opening quote is just before `start`."""
    return rust_literal(source, start)[0]


def rust_literal(source, start):
    """The text of the Rust string literal whose opening quote is just before
    `start`, and the index of its closing quote."""
    text = []
    index = start
    while True:
        char = source[index]
        if char == '"':
            return "".join(text), index
        if char != "\\":
            text.append(char)
            index += 1
            continue
        escape = source[index + 1]
        if escape == "\n":
            # A line continuation also drops the next line's indentation.
            index += 2
            while source[index] in " \t\n\r":
                index += 1
        elif escape == "u":
            end = source.index("}", index)
            text.append(chr(int(source[index + 3 : end], 16)))
            index = end + 1
        else:
            text.append(ESCAPES[escape])
            index += 2


def source_texts():
    """Returns {text: [files]} in the order the texts first appear, and
    {text: plural} for the texts of tr_plural(), keyed by their singular."""
    texts = {}
    plurals = {}
    for path in sorted(ROOT.glob("crates/*/src/**/*.rs")):
        source = path.read_text(encoding="utf-8")
        # Tests sit at the end of a file and need no translations.
        source = source.split("#[cfg(test)]\nmod tests")[0]
        texts_in(source, path.relative_to(ROOT).as_posix(), texts, plurals)
    return texts, plurals


def texts_in(source, relative, texts, plurals):
    """Adds the texts of the Rust `source` to `texts`, and those of
    tr_plural() to `plurals` too."""
    for match in CALL.finditer(source):
        text, end = rust_literal(source, match.end())
        if match.group(1) == "tr_plural":
            following = NEXT_TEXT.match(source, end)
            if not following:
                sys.exit(f"{relative}: tr_plural() needs two texts: {text!r}")
            plurals[text] = rust_string(source, following.end())
        files = texts.setdefault(text, [])
        if relative not in files:
            files.append(relative)


def manifest_texts():
    """Returns {text: [files]} for the titles, descriptions and option titles of
    the settings that the plugins in plugins/ list in their manifests. The app
    shows them on a plugin's page and translates them with its own catalog."""
    texts = {}
    for path in sorted(ROOT.glob("plugins/*/manifest.json")):
        manifest = json.loads(path.read_text(encoding="utf-8"))
        relative = path.relative_to(ROOT).as_posix()
        for setting in manifest.get("settings", []):
            options = [option.get("title") for option in setting.get("options", [])]
            for text in (setting.get("title"), setting.get("description"), *options):
                if text:
                    files = texts.setdefault(text, [])
                    if relative not in files:
                        files.append(relative)
    return texts


def packaging_texts():
    """Returns {text: [files]} for the packaging templates, as xgettext reads them.

    msgfmt looks the texts up exactly as xgettext extracts them, with the
    whitespace of the XML paragraphs folded, so the script takes xgettext's word.
    """
    result = subprocess.run(
        ["xgettext", "--from-code=UTF-8", "--omit-header", "--no-wrap", "-o", "-", *PACKAGING],
        cwd=ROOT, capture_output=True, text=True,
    )
    if result.returncode != 0:
        sys.exit(f"xgettext failed:\n{result.stderr}")
    texts = {}
    files = []
    for line in result.stdout.splitlines():
        if line.startswith("#:"):
            files += [reference.rsplit(":", 1)[0] for reference in line[2:].split()]
        elif line.startswith("msgid "):
            text = po_string(line[6:])
            if text:
                entry = texts.setdefault(text, [])
                entry += [file for file in dict.fromkeys(files) if file not in entry]
            files = []
    return texts


def read_po(path):
    """Returns {msgid: msgstr} of a catalog, without the header and fuzzy
    entries. A plural text's msgstr is the list of its forms, and only a
    plural text with every form translated is there."""
    entries = {}
    if not path.exists():
        return entries
    fields = {}
    field = None
    fuzzy = False

    def finish():
        msgid = fields.get("msgid")
        if not msgid or fuzzy:
            return
        if "msgid_plural" in fields:
            count = sum(key.startswith("msgstr[") for key in fields)
            forms = [fields.get(f"msgstr[{index}]", "") for index in range(count)]
            if forms and all(forms):
                entries[msgid] = forms
        elif fields.get("msgstr"):
            entries[msgid] = fields["msgstr"]

    for raw in path.read_text(encoding="utf-8").splitlines() + [""]:
        line = raw.strip()
        keyword = re.fullmatch(r'(msgid|msgid_plural|msgstr(?:\[[0-9]+\])?)\s+(".*")', line)
        if not line:
            finish()
            fields = {}
            field = None
            fuzzy = False
        elif line.startswith("#,"):
            fuzzy = "fuzzy" in line
        elif line.startswith("#"):
            continue
        elif keyword:
            field = keyword.group(1)
            fields[field] = po_string(keyword.group(2))
        elif line.startswith('"') and field:
            fields[field] += po_string(line)
    return entries


def po_string(quoted):
    """The text of one quoted PO string."""
    body = quoted.strip()[1:-1]
    return re.sub(r'\\(.)', lambda m: ESCAPES.get(m.group(1), m.group(1)), body)


def po_quote(text):
    escaped = text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\t", "\\t")
    return f'"{escaped}"'


def plural_forms(language):
    """The Plural-Forms header of `language`; the template's for none."""
    if not language:
        return TEMPLATE_PLURAL_FORMS
    if language not in PLURAL_FORMS:
        sys.exit(f"Add the plural forms of {language} to PLURAL_FORMS in {Path(__file__).name}.")
    return PLURAL_FORMS[language]


def form_count(language):
    """How many forms a plural text has in `language`; 2 in the template."""
    match = re.match(r"nplurals=([0-9]+);", plural_forms(language))
    return int(match.group(1)) if match else 2


def header(language):
    lines = [
        "Project-Id-Version: typewhisper",
        "Report-Msgid-Bugs-To: https://github.com/TypeWhisper/typewhisper-linux/issues",
        "Language: " + language,
        "MIME-Version: 1.0",
        "Content-Type: text/plain; charset=UTF-8",
        "Content-Transfer-Encoding: 8bit",
        "Plural-Forms: " + plural_forms(language),
    ]
    return 'msgid ""\nmsgstr ""\n' + "".join(po_quote(line + "\n") + "\n" for line in lines)


def render(texts, translations, language, plurals=None):
    plurals = plurals or {}
    title = f"translations into {language}" if language else "message template"
    parts = [
        f"# TypeWhisper for Linux: {title}.\n"
        "# Generated by tools/i18n/update-translations.py; edit only the msgstr lines.\n"
        "# This file is distributed under the same license as TypeWhisper (GPL-3.0-or-later).\n"
        + header(language)
    ]
    for text, files in texts.items():
        placeholders = sorted(set(LINUX_PLACEHOLDER.findall(text + plurals.get(text, ""))))
        comment = f"#. Leave {' and '.join(placeholders)} as it is.\n" if placeholders else ""
        entry = comment + f"#: {' '.join(files)}\n" + f"msgid {po_quote(text)}\n"
        if text in plurals:
            forms = translations.get(text) or [""] * form_count(language)
            entry += f"msgid_plural {po_quote(plurals[text])}\n"
            entry += "".join(f"msgstr[{index}] {po_quote(form)}\n" for index, form in enumerate(forms))
        else:
            entry += f"msgstr {po_quote(translations.get(text, ''))}\n"
        parts.append(entry)
    return "\n".join(parts)


def fits(text, translation, plurals, language):
    """Whether `translation` has the shape `text` needs in `language`: one
    text, or for a plural text one for each of the language's forms."""
    if text not in plurals:
        return isinstance(translation, str)
    return isinstance(translation, list) and len(translation) == form_count(language)


def mac_translations(path, mac_language):
    """{English text: translation} for every translated Mac string without placeholders."""
    result = {}
    for key, entry in json.loads(Path(path).read_text(encoding="utf-8"))["strings"].items():
        localizations = entry.get("localizations", {})
        english = localizations.get("en", {}).get("stringUnit", {}).get("value", key)
        unit = localizations.get(mac_language, {}).get("stringUnit")
        if not unit or unit.get("state") != "translated" or not unit.get("value"):
            continue
        value = unit["value"]
        if MAC_SPECIFIER.search(english) or MAC_SPECIFIER.search(value):
            continue
        result.setdefault(english, value)
        result.setdefault(key, value)
    return result


def placeholder_problems(text, translation):
    """What is wrong with the placeholders of `translation`; empty when it keeps those of `text`.
    A plural text's translation is the list of its forms, each checked on its own."""
    if isinstance(translation, list):
        problems = []
        for form in translation:
            problems += [problem for problem in placeholder_problems(text, form) if problem not in problems]
        return problems
    expected = sorted(LINUX_PLACEHOLDER.findall(text))
    found = sorted(LINUX_PLACEHOLDER.findall(translation))
    problems = [f"missing {name}" for name in expected if name not in found]
    problems += [f"unknown {name}" for name in found if name not in expected]
    if not problems and expected != found:
        problems.append("placeholders repeated")
    # The desktop file's keywords are a list that ends with a semicolon.
    if text.endswith(";") and not translation.endswith(";"):
        problems.append("keyword list without the final ;")
    return problems


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("catalog", nargs="?", help="the macOS Localizable.xcstrings to take translations from")
    parser.add_argument("--check", action="store_true", help="change nothing; fail if a catalog is out of date or incomplete")
    arguments = parser.parse_args()

    texts, plurals = source_texts()
    for text, files in [*manifest_texts().items(), *packaging_texts().items()]:
        entry = texts.setdefault(text, [])
        entry += [file for file in files if file not in entry]
    languages = (PO_DIR / "LINGUAS").read_text(encoding="utf-8").split()
    stale = []
    missing = 0
    broken = 0
    outputs = {PO_DIR / f"{DOMAIN}.pot": render(texts, {}, "", plurals)}
    for language in languages:
        path = PO_DIR / f"{language}.po"
        existing = read_po(path)
        translations = {
            text: existing[text]
            for text in texts
            if text in existing and fits(text, existing[text], plurals, language)
        }
        imported = 0
        if arguments.catalog:
            mac = mac_translations(arguments.catalog, MAC_LANGUAGES.get(language, language))
            for text in texts:
                if text not in translations and text in mac and not LINUX_PLACEHOLDER.search(text):
                    translations[text] = mac[text]
                    imported += 1
        outputs[path] = render(texts, translations, language, plurals)
        todo = [text for text in texts if text not in translations]
        dropped = sorted(existing.keys() - texts.keys())
        missing += len(todo)
        print(f"{language}: {imported} imported, {len(todo)} missing, {len(dropped)} no longer used")
        for text in todo:
            print("  missing: " + json.dumps(text, ensure_ascii=False))
        for text, translation in translations.items():
            problems = placeholder_problems(plurals.get(text, text), translation)
            broken += bool(problems)
            if problems:
                print(f"  {', '.join(problems)}: " + json.dumps(text, ensure_ascii=False))
    for path, content in outputs.items():
        current = path.read_text(encoding="utf-8") if path.exists() else None
        if current == content:
            continue
        if arguments.check:
            stale.append(path.relative_to(ROOT).as_posix())
        else:
            with path.open("w", encoding="utf-8", newline="\n") as file:
                file.write(content)
    for path in stale:
        print(f"out of date: {path} (run tools/i18n/update-translations.py)")
    return 1 if stale or broken or (arguments.check and missing) else 0


if __name__ == "__main__":
    sys.exit(main())

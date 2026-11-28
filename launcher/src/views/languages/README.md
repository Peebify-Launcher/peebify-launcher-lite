# Translating Peebify Launcher

Every piece of text in the launcher lives in `en.json`. Each other `.json` file in this
folder is a translation of it.

## Starting a new language

1. Copy `en.json` and name the copy with the language code, e.g. `de.json`, `pt-BR.json`
   or `ja.json`.
2. Fill in `_meta` at the top:
   - `name`: the language's own name, shown in the picker (`"Deutsch"`, `"日本語"`).
   - `englishName`: its English name (`"German"`).
   - `locale`: the locale used for dates and numbers (`"de"`, `"pt-BR"`).
   - `authors`: your name(s), comma-separated.
3. Translate the values on the right. Never change the keys on the left.
4. Add the file to `FILES` in `launcher/src/views/lib/i18n.rs`, then run
   `cargo test -p peebify-launcher i18n` from the repo root to check it.

You don't have to finish in one go. Anything you delete or haven't translated yet
shows in English.

## Rules for values

- **Keep `{placeholders}` as they are.** `"Uninstall {game}?"` becomes
  `"{game} deinstallieren?"`; `{game}` is swapped for the game's name. You can move a
  placeholder, but don't rename or translate it.
- **Keep `<tags>` as they are.** In `"Remove <b>{name}</b>?"` the text between `<b>`
  and `</b>` is shown in bold. Translate the text inside, keep the tags around it.
- **Plurals.** Keys ending in `_one` / `_other` are forms of one string chosen by a
  number. Add the forms your language needs: `_zero`, `_one`, `_two`, `_few`, `_many`,
  `_other` (see the [CLDR plural rules](https://www.unicode.org/cldr/charts/latest/supplemental/language_plural_rules.html)).
  `_other` is always required.
- Game names, "Peebify", "GameBanana" and other names stay as they are.

## Updating a translation

When the launcher adds or changes text, `en.json` changes; compare your file with it to
find the new keys. Run `cargo test -p peebify-launcher i18n`: keys it calls "not in
en.json" were renamed or removed; delete them. It also names every placeholder or tag
that differs from English and every plural set without `_other`.

## For developers

- Add new text to `en.json`, never inline. The views read it through `t`, `tv` (with
  placeholders and plurals) and `rich` (text with keycaps, the live timer or words only
  screen readers hear) from `views/lib/i18n.rs`.
- The in-game HUD's text goes under `hud`.
- `cargo test -p peebify-launcher i18n` fails when the views ask for a key that does not
  exist, when a string in `en.json` is no longer used, or when a translation breaks the
  rules above. A key built at run time is listed by its prefix in `DYNAMIC` in that test.

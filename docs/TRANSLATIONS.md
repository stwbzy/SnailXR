# Translations

The Quest menu and SnailXR Server are in 36 languages. English and Spanish were written by the
project; **the other 34 are automatic translations that no native speaker has reviewed**.
Corrections are welcome.

## Correct a text

| Where the text is | File |
|---|---|
| Quest menu, watch, keyboard, desktop toolbar | `crates/snail-ui/src/i18n/<language>.rs` |
| SnailXR Server window on the PC | `apps/snailxr-hub/src/lang/<language>.rs` |
| Summary of missed notifications | `UNREAD` in `apps/snail-server/src/notifications.rs` |

1. Change the text on the right. Leave what is in braces (`{program}`) as it is, and also the OBS
   source names «SnailXR (VR view)» and «VRChat camera (SnailXR)».
2. For Japanese, Korean or Chinese, run `tools/subset_language_fonts.py` again: the embedded fonts
   only have the characters that the texts use.
3. Run the tests. They fail when a text does not fit in its place or a character has no font:

```sh
cargo test -p snail-ui
cargo test -p snail-quest
(cd apps/snailxr-hub && cargo test)
```

Most labels have little room, so prefer the short word.

## Add a language

Add it to `Language` in `crates/snail-ui/src/i18n.rs` (with its own name and its locale codes) and
to `languages!` in `apps/snailxr-hub/src/lang.rs`, and create both files. Languages written from right to left
or whose letters join (Arabic, Hebrew, Persian, Hindi, Bengali, Thai) are not possible yet: the text
engine places one glyph after another.

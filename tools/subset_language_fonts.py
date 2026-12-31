#!/usr/bin/env python3
"""Genera las fuentes de los idiomas del menú y de SnailXR Server.

Uso (solo herramienta de desarrollo, necesita fontTools):

    python3 tools/subset_language_fonts.py <carpeta-de-fuentes>

<carpeta-de-fuentes> contiene las fuentes variables de github.com/google/fonts con estos
nombres: NotoSans.ttf, MPLUS1.ttf, NotoSansKR.ttf, NotoSansSC.ttf, NotoSansTC.ttf e Inter.ttf.

Hay que repetirlo al cambiar una traducción al japonés, coreano o chino: de esas escrituras solo
se guardan los caracteres que usan los textos. Un test avisa si falta alguno.
"""

import os
import sys

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FONTS = os.path.join(ROOT, "crates/snail-ui/assets/fonts")
HUB = os.path.join(ROOT, "apps/snailxr-hub/assets")
MENU_TEXTS = os.path.join(ROOT, "crates/snail-ui/src/i18n")
HUB_TEXTS = os.path.join(ROOT, "apps/snailxr-hub/src/lang")
LATIN1 = "U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026"
LATIN = (
    "U+0100-017F,U+0192,U+01A0,U+01A1,U+01AF,U+01B0,U+0218-021B,U+1E9E,U+1EA0-1EF9,"
    "U+201A,U+201E,U+2039,U+203A,U+20AB,U+20AC,U+2192"
)
GREEK_CYRILLIC = "U+0384-03CE,U+0400-045F,U+0490,U+0491,U+2116"
WEIGHTS = [("Medium", 500), ("Bold", 700)]


def codes(unicodes):
    return set(subset.parse_unicodes(unicodes))


def is_wide(code):
    """Kana, hangul, han y su puntuación."""
    return (
        0x3000 <= code <= 0x30FF
        or 0x3400 <= code <= 0x9FFF
        or 0xAC00 <= code <= 0xD7A3
        or 0xFF00 <= code <= 0xFFEF
    )


def used_by(language):
    """Caracteres asiáticos de los textos de un idioma y de su nombre."""
    text = ""
    for folder in (MENU_TEXTS, HUB_TEXTS):
        path = os.path.join(folder, f"{language}.rs")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as file:
                text += file.read()
    return {ord(c) for c in text if is_wide(ord(c))}


def save(source, destination, wanted, axes):
    font = TTFont(source)
    try:
        font = instancer.instantiateVariableFont(font, axes, updateFontNames=True)
    except Exception:  # Sin valores STAT para ese peso: se dejan los nombres.
        font = instancer.instantiateVariableFont(TTFont(source), axes)
    options = subset.Options()
    options.layout_features = []
    options.hinting = False
    options.drop_tables += ["GPOS", "GSUB", "GDEF", "DSIG", "STAT", "VORG", "BASE", "vhea", "vmtx"]
    options.name_IDs = ["*"]
    options.name_languages = [0x409]
    options.notdef_outline = True
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=sorted(wanted))
    subsetter.subset(font)
    font.save(destination)
    print(os.path.relpath(destination, ROOT), os.path.getsize(destination), len(font.getBestCmap()))


def main():
    source = sys.argv[1]
    at = lambda name: os.path.join(source, name)
    wide = [
        ("NotoSans.ttf", "NotoSans", "Wide", codes(LATIN + "," + GREEK_CYRILLIC), {"wdth": 100}),
        ("MPLUS1.ttf", "MPlus1", "Wide", codes(LATIN) | used_by("ja"), {}),
        ("NotoSansKR.ttf", "NotoSansKR", "Menu", used_by("ko"), {}),
        ("NotoSansSC.ttf", "NotoSansSC", "Menu", used_by("zh_hans"), {}),
        ("NotoSansTC.ttf", "NotoSansTC", "Menu", used_by("zh_hant"), {}),
    ]
    for file, name, kind, wanted, extra in wide:
        for style, weight in WEIGHTS:
            destination = os.path.join(FONTS, f"{name}-{style}-{kind}.ttf")
            save(at(file), destination, wanted, {"wght": weight, **extra})
    window = codes(LATIN + "," + GREEK_CYRILLIC)
    for name, weight, size in [
        ("Inter-Text-Medium", 500, 14),
        ("Inter-Text-SemiBold", 600, 14),
        ("Inter-Display-SemiBold", 600, 32),
    ]:
        destination = os.path.join(HUB, f"{name}-Wide.ttf")
        save(at("Inter.ttf"), destination, window, {"wght": weight, "opsz": size})


if __name__ == "__main__":
    main()

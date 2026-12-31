# Fuentes embebidas

## Noto Sans (por defecto)

`NotoSans-Medium-Latin1.ttf` y `NotoSans-Bold-Latin1.ttf` son subconjuntos de Noto Sans
2.015 (The Noto Project Authors), bajo la SIL Open Font License 1.1 (`OFL.txt`).
Son **datos**, no dependencias de código: `snail-ui` las lee con su propio parser TrueType.

Generadas con fontTools (solo herramienta de desarrollo):

```sh
U="U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026"
pyftsubset NotoSans-Medium.ttf --unicodes="$U" --layout-features='' --no-hinting \
  --drop-tables+=GPOS,GSUB,GDEF,DSIG,STAT --name-IDs='*' --notdef-outline \
  --output-file=NotoSans-Medium-Latin1.ttf
```

Cobertura: ASCII, Latin-1 (á é í ó ú ñ ü ¿ ¡ …), comillas tipográficas, guiones, `•` y `…`.
Noto Sans no trae flechas ni símbolos: los iconos (✕, borrar, flecha, check) se dibujan con
primitivas en `icons::draw_icon`. Un test de `i18n` falla si algún texto usa un carácter que no está aquí.

## Fuentes de las apariencias (BUB-2)

Cada apariencia del menú Rocío usa una categoría de fuentes: una familia para títulos y otra
para el resto (`FontCategory` en `src/fonts.rs`).

| Categoría | Apariencia | Títulos | Texto |
|---|---|---|---|
| Técnica geométrica | Nácar | Sora | Noto Sans |
| Humanista brillante | Frutiger aéreo | Nunito | Open Sans |
| Redonda suave | Cream & bubbles | Fredoka | Lexend |
| Chicle | Pink bubblegum | Baloo 2 | Nunito |
| Consola | Rocío, Azul, Rojo, Plata y el menú «Arpa» | M PLUS 1 | M PLUS 1 |

| Archivos | Origen (google/fonts) | Licencia |
|---|---|---|
| `Sora-{Medium,Bold}-Latin1.ttf` | `ofl/sora/Sora[wght].ttf` 2.000 | OFL-1.1, `OFL-Sora.txt` |
| `Nunito-{Medium,Bold}-Latin1.ttf` | `ofl/nunito/Nunito[wght].ttf` 3.602 | OFL-1.1, `OFL-Nunito.txt` |
| `OpenSans-{Medium,Bold}-Latin1.ttf` | `ofl/opensans/OpenSans[wdth,wght].ttf` 3.003 (wdth 100) | OFL-1.1, `OFL-OpenSans.txt` |
| `Fredoka-{Medium,Bold}-Latin1.ttf` | `ofl/fredoka/Fredoka[wdth,wght].ttf` 2.001 (wdth 100) | OFL-1.1, `OFL-Fredoka.txt` |
| `Lexend-{Medium,Bold}-Latin1.ttf` | `ofl/lexend/Lexend[wght].ttf` 1.007 | OFL-1.1, `OFL-Lexend.txt` |
| `Baloo2-{Medium,Bold}-Latin1.ttf` | `ofl/baloo2/Baloo2[wght].ttf` 1.700 | OFL-1.1, `OFL-Baloo2.txt` |
| `MPlus1-{Medium,Bold}-Latin1.ttf` | `ofl/mplus1/MPLUS1[wght].ttf` 1.100 | OFL-1.1, `OFL-MPlus1.txt` |

Todas tienen contornos TrueType (`glyf`). Como el parser no aplica `gvar`, de cada fuente
variable se sacan **instancias estáticas** Medium (500) y Bold (700) con
`fontTools.varLib.instancer`. Después se recortan con la misma receta de arriba. Lo hace
`tools/subset_appearance_fonts.py`:

```sh
python3 tools/subset_appearance_fonts.py <copia-de-google-fonts> <salida>
```

Las 14 ocupan unos 290 KB en total. Fredoka no trae el guion blando (U+00AD), que no se
dibuja. El único nombre reservado de estas licencias es «RevReading Lexend», que no se usa.

Las familias tienen alturas de mayúscula distintas (Baloo 2: 0,60 em; Noto: 0,714 em).
`Fonts` escala cada una para que su altura de mayúscula coincida con la de Noto Sans, así
que cambiar de apariencia no mueve la maquetación. Los tests comprueban que cada familia
carga, que cubre todos los `TextId` en los dos idiomas y que la altura de mayúscula coincide.

## Fuentes de los idiomas

Lo que no está en Latin-1 sale de una fuente de reserva: `Fonts` la busca carácter a carácter,
así que todas las apariencias muestran todos los idiomas.

| Archivos | Para | Origen (google/fonts) | Licencia |
|---|---|---|---|
| `NotoSans-{Medium,Bold}-Wide.ttf` | Latino ampliado, vietnamita, griego y cirílico | `ofl/notosans/NotoSans[wdth,wght].ttf` | OFL-1.1, `OFL.txt` |
| `MPlus1-{Medium,Bold}-Wide.ttf` | Latino ampliado y japonés | `ofl/mplus1/MPLUS1[wght].ttf` | OFL-1.1, `OFL-MPlus1.txt` |
| `NotoSansKR-{Medium,Bold}-Menu.ttf` | Coreano | `ofl/notosanskr/NotoSansKR[wght].ttf` | OFL-1.1, `OFL-NotoSansCJK.txt` |
| `NotoSansSC-{Medium,Bold}-Menu.ttf` | Chino simplificado | `ofl/notosanssc/NotoSansSC[wght].ttf` | OFL-1.1, `OFL-NotoSansCJK.txt` |
| `NotoSansTC-{Medium,Bold}-Menu.ttf` | Chino tradicional | `ofl/notosanstc/NotoSansTC[wght].ttf` | OFL-1.1, `OFL-NotoSansCJK.txt` |

Ocupan 1,3 MB. Las genera `tools/subset_language_fonts.py`, que también hace las de la ventana de
SnailXR Server. Del japonés, coreano y chino **solo se guardan los caracteres que usan los
textos**: al cambiar uno hay que volver a pasar la herramienta (un test avisa si falta alguno).
El nombre reservado de esta licencia es «Source», que no se usa.

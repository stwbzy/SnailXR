# Recursos de SnailXR Server

## Fuente monoespaciada

`NotoSansMono-Regular-Latin1.ttf` es un subconjunto de Noto Sans Mono 2.014 (The Noto Project Authors), bajo la
SIL Open Font License 1.1 (`OFL.txt`). Se usa para las órdenes y el registro. Generada con la receta de
`crates/snail-ui/assets/fonts/README.md`:

```sh
U="U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026"
pyftsubset NotoSansMono-Regular.ttf --unicodes="$U" --layout-features='' --no-hinting \
  --drop-tables+=GPOS,GSUB,GDEF,DSIG,STAT --name-IDs='*' --notdef-outline \
  --output-file=NotoSansMono-Regular-Latin1.ttf
```

## Fuentes de la interfaz

Subconjuntos de Inter 4 (The Inter Project Authors), bajo la SIL Open Font License 1.1 (`OFL-Inter.txt`), con
los mismos caracteres que la monoespaciada. Salen de la fuente variable, fijada en cada peso y tamaño óptico:

| Archivo | Uso |
| --- | --- |
| `Inter-Text-Medium-Latin1.ttf` | Texto |
| `Inter-Text-SemiBold-Latin1.ttf` | Botones, cifras y nombres de módulo |
| `Inter-Display-SemiBold-Latin1.ttf` | Títulos |

Las tres `Inter-…-Wide.ttf` tienen lo que falta para los otros idiomas: latino ampliado, vietnamita, griego y
cirílico. Las genera `tools/subset_language_fonts.py`, en la raíz del repositorio. El japonés, el coreano y el
chino salen de las fuentes del menú (`crates/snail-ui/assets/fonts`).

## Imágenes

Píxeles sin cabecera, para no necesitar un decodificador:

- `visor-claro.rgba` y `visor-oscuro.rgba`: el visor de la tarjeta de conexión para cada aspecto, 288 × 214,
  RGBA de 8 bits con el color multiplicado por el alfa.
- `lag-128.a8`: la silueta del caracol para la bandeja, 128 × 128, un byte de cobertura por píxel.

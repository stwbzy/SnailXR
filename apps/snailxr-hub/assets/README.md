# Fuente monoespaciada

`NotoSansMono-Regular-Latin1.ttf` es un subconjunto de Noto Sans Mono 2.014 (The Noto Project Authors), bajo la
SIL Open Font License 1.1 (`OFL.txt`). Se usa para las órdenes y el registro. Generada con la receta de
`crates/snail-ui/assets/fonts/README.md`:

```sh
U="U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026"
pyftsubset NotoSansMono-Regular.ttf --unicodes="$U" --layout-features='' --no-hinting \
  --drop-tables+=GPOS,GSUB,GDEF,DSIG,STAT --name-IDs='*' --notdef-outline \
  --output-file=NotoSansMono-Regular-Latin1.ttf
```

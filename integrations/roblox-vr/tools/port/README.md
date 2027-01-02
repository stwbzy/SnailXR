# Porte a Roblox 2.745.1142 (build 791c3f9, versionCode 20136)

Referencia conocida: 3222 (2.742.1059). Todo se ejecuta con
`build-roblox-launcher-deps/venv/bin/python -I` (capstone 5).

## Hecho
- Offsets VR: `vr-offsets-2.745.1142.json`. La misma herramienta reproduce
  exactamente los de la 3222. Sin probar en ejecución.
  Cambios: puntero selector 0x100, base 0x164, head scale 0x128;
  createFramebuffer en vtable+0x1a0.

## Falta: perfil de arranque (host ABI)
`launcher.py derive` falla en la firma `small-allocate`.
`match_startup_functions.py <find_vr_offsets.py> <ref.so> <nuevo.so> <roblox_host_abi_reference.json>`
localiza por similitud: usable-size, reallocate, allocate, aligned-allocate,
arena_initializer, thread_initializer, ctor2. Sin localizar: small-allocate,
free, los tres inicializadores de datos, registry_initializer (0.60), ctor3-5.
Después: añadir el contrato VR y el perfil en el overlay, canary, prueba.

La 3222 sigue siendo la versión activa.

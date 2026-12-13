/* Checks that the hand-written libobs FFI in ../src/obs.rs matches the
 * installed libobs headers. Compiled (syntax only) by
 * integrations/obs-snailxr/build.sh before linking the Rust source. */
#include <obs-module.h>
#include <graphics/graphics.h>
#include <stddef.h>

#define SAME(a, b) _Static_assert((a) == (b), #a " differs from src/obs.rs")

SAME(offsetof(struct obs_source_info, get_name), 16);
SAME(offsetof(struct obs_source_info, hide), 104);
SAME(offsetof(struct obs_source_info, video_render), 120);
SAME(offsetof(struct obs_source_info, icon_type), 288);
SAME(sizeof(enum obs_source_type), 4);
SAME(sizeof(enum obs_icon_type), 4);

SAME(LOG_WARNING, 200);
SAME(LOG_INFO, 300);
SAME(OBS_SOURCE_TYPE_INPUT, 0);
SAME(OBS_SOURCE_VIDEO, 1 << 0);
SAME(OBS_SOURCE_CUSTOM_DRAW, 1 << 3);
SAME(OBS_SOURCE_DO_NOT_DUPLICATE, 1 << 7);
SAME(OBS_ICON_TYPE_GAME_CAPTURE, 8);
SAME(OBS_TEXT_DEFAULT, 0);
SAME(OBS_TEXT_INFO, 3);
SAME(OBS_COMBO_TYPE_LIST, 2);
SAME(OBS_COMBO_FORMAT_INT, 1);
SAME(OBS_EFFECT_DEFAULT, 0);
SAME(GS_RGBA, 3);
SAME(GS_DYNAMIC, 1 << 1);
SAME(GS_FLIP_U, 1 << 0);
SAME(GS_FLIP_V, 1 << 1);
SAME(sizeof(long long), 8);

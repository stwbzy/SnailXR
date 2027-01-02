import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import launcher

SAMPLE_ID = "3222-25aa7fd31008a744c3c99f717e7d16d81d371d12"


class EnvironmentTests(unittest.TestCase):
    def test_credentials_and_overrides_are_not_inherited(self):
        inherited = {
            "MOCKTAIL_COOKIE_FILE": "/private/cookie",
            "MOCKTAIL_ROBLOX_COOKIES": "secret",
            "MOCKTAIL_USE_REAL_SOBER_PATHS": "1",
            "MOCKTAIL_ALLOW_CANDIDATE_HOST_ABI": "1",
            "MOCKTAIL_SKIP_LIBROBLOX_CTORS": "1",
            "MOCKTAIL_HOST_ABI_PROFILE_FILE": "/unsafe/profile.json",
            "ROBLOX_LIB_PATH": "/unsafe/library.so",
            "LD_PRELOAD": "/unsafe/preload.so",
            "LD_AUDIT": "/unsafe/audit.so",
            "XR_RUNTIME_JSON": "/global/runtime.json",
            "SNAILXR_ROBLOX_EXPERIMENTAL_BUILD": "forced",
        }
        env = launcher.environment(inherited=inherited)
        self.assertEqual(env["MOCKTAIL_USE_REAL_SOBER_PATHS"], "0")
        for name in inherited.keys() - {"MOCKTAIL_USE_REAL_SOBER_PATHS"}:
            self.assertNotIn(name, env)

    def test_private_roots(self):
        state = Path("/isolated/state")
        env = launcher.environment(state, {})
        self.assertEqual(env["HOME"], str(state / "home"))
        self.assertEqual(env["MOCKTAIL_AUTH_ROOT"], str(state / "auth"))
        for kind in ("config", "data", "cache", "state"):
            self.assertEqual(env[f"MOCKTAIL_{kind.upper()}_ROOT"], str(state / kind))
            self.assertEqual(env[f"XDG_{kind.upper()}_HOME"], str(state / kind))

    def test_desktop_default_and_explicit_libraries(self):
        env = launcher.environment(inherited={"MOCKTAIL_VR_ENABLED": "1", "PATH": "/unsafe"})
        self.assertEqual(env["MOCKTAIL_VR_ENABLED"], "0")
        self.assertEqual(env["PATH"], "/usr/bin:/bin")
        if (launcher.DEPS / "lib").is_dir():
            self.assertEqual(env["LD_LIBRARY_PATH"], str(launcher.DEPS / "lib"))
            self.assertNotIn(str(launcher.BUILD), env["LD_LIBRARY_PATH"].split(":"))

    def test_display_and_audio_session_preserved(self):
        inherited = {"WAYLAND_DISPLAY": "wayland-1", "XDG_RUNTIME_DIR": "/run/user/1000",
                     "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus",
                     "PIPEWIRE_REMOTE": "pipewire-0"}
        env = launcher.environment(inherited=inherited)
        for name, value in inherited.items():
            if name != "XDG_RUNTIME_DIR":
                self.assertEqual(env[name], value)
        self.assertEqual(env["SNAILXR_ROBLOX_SESSION_RUNTIME"], inherited["XDG_RUNTIME_DIR"])
        self.assertEqual(env["XDG_RUNTIME_DIR"], f"/run/user/{os.getuid()}")


class PathTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def test_payload_id_cannot_inject_arguments_or_escape(self):
        for value in ("../elsewhere", "3056-abc", "0-" + "a" * 40,
                      "3056-" + "a" * 40 + "/../other", "--force"):
            with self.subTest(value=value), self.assertRaises(launcher.LauncherError):
                launcher.payload_path(value, self.root)

    def test_payload_symlink_rejected(self):
        parent = self.root / "data/payloads"
        parent.mkdir(parents=True)
        (parent / SAMPLE_ID).symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(launcher.LauncherError):
            launcher.payload_path(SAMPLE_ID, self.root)

    def test_metadata_symlink_rejected(self):
        path = self.root / "metadata.json"
        path.write_text("{}", encoding="utf-8")
        link = self.root / "link.json"
        link.symlink_to(path)
        with self.assertRaises(launcher.LauncherError):
            launcher.document(link)

    def test_metadata_requires_object(self):
        path = self.root / "metadata.json"
        path.write_text("[]", encoding="utf-8")
        with self.assertRaises(launcher.LauncherError):
            launcher.document(path)

    def test_private_directory_permissions(self):
        path = self.root / "private"
        launcher.private_directory(path)
        self.assertEqual(path.stat().st_mode & 0o777, 0o700)

    def test_private_directory_symlink_rejected(self):
        path = self.root / "private"
        path.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(launcher.LauncherError):
            launcher.private_directory(path)

    def test_invalid_reference_rejected_before_derivation(self):
        path = self.root / "reference.so"
        path.write_bytes(b"not the approved ELF")
        with patch.object(launcher, "execute") as execute:
            with self.assertRaises(launcher.LauncherError):
                launcher.derive(SAMPLE_ID, path, {})
            execute.assert_not_called()

    def test_invalid_runtime_rejected_without_starting_guest(self):
        path = self.root / "runtime.json"
        path.write_text('{"runtime": []}', encoding="utf-8")
        with self.assertRaises(launcher.LauncherError):
            launcher.vr_environment({}, SAMPLE_ID, self.root, path)


def _bwrap_usable():
    bwrap = shutil.which("bwrap")
    if not bwrap:
        return False
    probe = subprocess.run(
        [bwrap, "--ro-bind", "/", "/", "/usr/bin/true"],
        capture_output=True,
    )
    return probe.returncode == 0


class SandboxTests(unittest.TestCase):
    def test_no_unsandboxed_fallback(self):
        with patch.object(launcher.shutil, "which", return_value=None):
            with self.assertRaises(launcher.LauncherError):
                launcher.sandbox(["/usr/bin/true"], {})

    def test_home_mask_and_readonly_root(self):
        with patch.object(launcher.shutil, "which", return_value="/usr/bin/bwrap"):
            args = launcher.sandbox(["/usr/bin/true"], {})
        self.assertIn(["--tmpfs", "/home"], [args[n:n+2] for n in range(len(args))])
        self.assertIn(["--ro-bind", "/", "/"], [args[n:n+3] for n in range(len(args))])
        self.assertNotIn("--not-a-security-boundary", args)

    @unittest.skipUnless(_bwrap_usable(), "usable bwrap userns required")
    def test_real_sandbox_hides_sober_home(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-roblox-test-") as temporary:
            state = Path(temporary)
            (state / "work").mkdir()
            (state / "runtime").mkdir()
            env = launcher.environment(state, {})
            command = launcher.sandbox(
                ["/usr/bin/test", "!", "-e", str(Path.home() / ".var/app/org.vinegarhq.Sober")], env, state)
            self.assertEqual(subprocess.run(command, env=env, capture_output=True).returncode, 0)

    @unittest.skipUnless(_bwrap_usable(), "usable bwrap userns required")
    def test_real_sandbox_cannot_write_payloads(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-roblox-test-") as temporary:
            state = Path(temporary)
            (state / "work").mkdir()
            (state / "runtime").mkdir()
            payloads = state / "data/payloads"
            payloads.mkdir(parents=True)
            marker = payloads / "unexpected-write"
            env = launcher.environment(state, {})
            command = launcher.sandbox(["/usr/bin/touch", str(marker)], env, state)
            result = subprocess.run(command, env=env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"Read-only file system", result.stderr)
            self.assertFalse(marker.exists())

    def test_force_flags_not_exposed(self):
        with self.assertRaises(SystemExit), patch("sys.stderr"):
            launcher.parser().parse_args(["vr", "--allow-unverified-build"])


class VrOptionsTests(unittest.TestCase):
    def test_snailxr_audio_and_mic_routing_are_default(self):
        env = launcher.environment(inherited={})
        sinks_reply = subprocess.CompletedProcess(
            [], 0, '[{"name":"snailxr_audio","description":"snailXR (Audio)"}]', ""
        )
        sources_reply = subprocess.CompletedProcess(
            [], 0, '[{"name":"snailxr_microphone","description":"snailXR (Microphone)"}]', ""
        )
        with patch.object(launcher.subprocess, "run", side_effect=[sinks_reply, sources_reply]) as run:
            result = launcher.configure_vr(env, "balanced", False, True, "auto", runtime_kind="snailxr")
        self.assertEqual(result["PULSE_SINK"], "snailxr_audio")
        self.assertEqual(result["MOCKTAIL_AUDIO_OUTPUT_DEVICE"], "snailXR (Audio)")
        self.assertEqual(result["PULSE_SOURCE"], "snailxr_microphone")
        self.assertEqual(result["MOCKTAIL_AUDIO_INPUT_DEVICE"], "snailXR (Microphone)")
        self.assertEqual(result["SDL_AUDIO_DRIVER"], "pulseaudio")
        self.assertEqual(result["MOCKTAIL_VR_DESKTOP_MIRROR"], "0")
        self.assertEqual(result["SNAILXR_ROBLOX_POINTER"], "aim")
        self.assertEqual(result["SNAILXR_ROBLOX_HOME_AUTO_CENTER"], "1")
        self.assertEqual(result["SNAILXR_ROBLOX_HOME_OFFSET"], "0,0,0")
        self.assertEqual(result["SNAILXR_ROBLOX_UI_SIZE"], "1920x1080")
        self.assertEqual(result["SNAILXR_ROBLOX_UI_SCALE"], "1.00")
        self.assertEqual(result["SNAILXR_ROBLOX_HIDE_WINDOW"], "1")
        self.assertEqual(result["SNAILXR_ROBLOX_HEADLESS_SURFACE"], "1")
        self.assertEqual(result["MOCKTAIL_SHOW_WINDOW_ON_FIRST_SWAP"], "0")
        self.assertEqual(result["MOCKTAIL_GRAPHICS_QUALITY"], "auto")
        self.assertEqual(run.call_count, 2)
        self.assertNotIn("PULSE_SINK", env)
        self.assertNotIn("PULSE_SOURCE", env)

    def test_missing_headset_audio_does_not_silently_play_on_desktop(self):
        reply = subprocess.CompletedProcess([], 0, '[]', "")
        with patch.object(launcher.subprocess, "run", return_value=reply):
            with self.assertRaises(launcher.LauncherError):
                launcher.configure_vr(launcher.environment(inherited={}), "balanced", False, False, "auto")

    def test_missing_headset_mic_fails_clearly(self):
        sinks_reply = subprocess.CompletedProcess(
            [], 0, '[{"name":"snailxr_audio","description":"snailXR (Audio)"}]', ""
        )
        sources_reply = subprocess.CompletedProcess([], 0, '[]', "")
        with patch.object(launcher.subprocess, "run", side_effect=[sinks_reply, sources_reply]):
            with self.assertRaises(launcher.LauncherError) as err:
                launcher.configure_vr(launcher.environment(inherited={}), "balanced", False, False, "auto")
        self.assertIn("snailxr_microphone", str(err.exception))

    def test_desktop_audio_and_mic_are_explicit_opt_outs(self):
        with patch.object(launcher.subprocess, "run") as run:
            result = launcher.configure_vr(
                launcher.environment(inherited={}), "legacy", True, False, "desktop", mic="desktop"
            )
        run.assert_not_called()
        self.assertNotIn("PULSE_SINK", result)
        self.assertNotIn("MOCKTAIL_AUDIO_OUTPUT_DEVICE", result)
        self.assertNotIn("PULSE_SOURCE", result)
        self.assertNotIn("MOCKTAIL_AUDIO_INPUT_DEVICE", result)
        self.assertNotIn("MOCKTAIL_GRAPHICS_QUALITY", result)

    def test_mic_disabled_sets_mocktail_disabled(self):
        with patch.object(launcher.subprocess, "run") as run:
            result = launcher.configure_vr(
                launcher.environment(inherited={}), "balanced", False, False, "desktop", mic="disabled"
            )
        run.assert_not_called()
        self.assertEqual(result["MOCKTAIL_AUDIO_INPUT_DEVICE"], "disabled")
        self.assertNotIn("PULSE_SOURCE", result)

    def test_audio_desktop_with_mic_auto_sets_pulseaudio_driver(self):
        sources_reply = subprocess.CompletedProcess(
            [], 0, '[{"name":"snailxr_microphone","description":"snailXR (Microphone)"}]', ""
        )
        with patch.object(launcher.subprocess, "run", return_value=sources_reply) as run:
            result = launcher.configure_vr(
                launcher.environment(inherited={}), "balanced", False, False, "desktop", mic="auto"
            )
        self.assertEqual(run.call_count, 1)
        self.assertEqual(result["SDL_AUDIO_DRIVER"], "pulseaudio")
        self.assertEqual(result["PULSE_SOURCE"], "snailxr_microphone")
        self.assertEqual(result["MOCKTAIL_AUDIO_INPUT_DEVICE"], "snailXR (Microphone)")
        self.assertNotIn("PULSE_SINK", result)

    def test_default_snailxr_runtime_prefers_installed_xdg_manifest(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-xdg-") as temporary:
            manifest = Path(temporary) / "snailxr/current/openxr/snailxr_openxr.json"
            manifest.parent.mkdir(parents=True)
            manifest.write_text("{}", encoding="utf-8")
            with patch.dict(os.environ, {"XDG_DATA_HOME": temporary}, clear=False):
                os.environ.pop("SNAILXR_OPENXR_MANIFEST", None)
                self.assertEqual(launcher.default_snailxr_runtime(), manifest)

    def test_vr_options_are_bounded(self):
        with self.assertRaises(SystemExit), patch("sys.stderr"):
            launcher.parser().parse_args(["vr", "--quality", "ultra-unbounded"])
        with self.assertRaises(launcher.LauncherError):
            launcher.sample_health(Path("unused"), float("nan"))
        with self.assertRaises(launcher.LauncherError):
            launcher.configure_vr(launcher.environment(inherited={}), "balanced", False, False, "desktop", mic="desktop", ui_size="99x99")
        with self.assertRaises(launcher.LauncherError):
            launcher.configure_vr(launcher.environment(inherited={}), "balanced", False, False, "desktop", mic="desktop", ui_scale="9.0")
        mirrored = launcher.configure_vr(
            launcher.environment(inherited={}), "balanced", True, False, "desktop", mic="desktop",
            ui_size="2560x1440", ui_scale="1.25", home_offset="0,0,-0.5"
        )
        self.assertEqual(mirrored["SNAILXR_ROBLOX_HIDE_WINDOW"], "0")
        self.assertEqual(mirrored["SNAILXR_ROBLOX_HEADLESS_SURFACE"], "0")
        self.assertEqual(mirrored["SNAILXR_ROBLOX_UI_SIZE"], "2560x1440")
        self.assertEqual(mirrored["SNAILXR_ROBLOX_UI_SCALE"], "1.25")
        self.assertEqual(mirrored["SNAILXR_ROBLOX_HOME_OFFSET"], "0,0,-0.5")

    def test_runtime_alias_resolution(self):
        kind, path = launcher.resolve_runtime_spec("snailxr")
        self.assertEqual(kind, "snailxr")
        self.assertTrue(str(path).endswith("snailxr_openxr.json"))
        kind2, _ = launcher.resolve_runtime_spec("wivrn")
        self.assertEqual(kind2, "wivrn")

    def test_vr_environment_uses_mocktail_compatible_runtime_value_for_snailxr(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-vr-env-") as temporary:
            root = Path(temporary)
            lib = root / "libsnailxr_openxr.so"
            lib.write_bytes(b"")
            manifest = root / "snailxr_openxr.json"
            manifest.write_text(
                f'{{"file_format_version":"1.0.0","runtime":{{"library_path":"{lib}"}}}}',
                encoding="utf-8",
            )
            env = launcher.environment(inherited={})
            with patch.object(launcher, "resolve_runtime_spec", return_value=("snailxr", manifest)), \
                 patch.object(Path, "is_socket", return_value=True):
                result, kind, resolved = launcher.vr_environment(env, "3222-abcd", root, "snailxr")
            self.assertEqual(kind, "snailxr")
            self.assertEqual(resolved, manifest)
            self.assertEqual(result["XR_RUNTIME_JSON"], str(manifest))
            self.assertEqual(result["MOCKTAIL_VR_ENABLED"], "1")
            self.assertEqual(result["MOCKTAIL_VR_RUNTIME"], "system")
            if launcher.default_snailxr_run_dir().is_dir():
                self.assertLess(len(result["SNAILXR_POSE_SOCKET"].encode()), 108)
                self.assertLess(len(result["SNAILXR_FRAME_SOCKET"].encode()), 108)
                self.assertTrue(result["SNAILXR_TEXT_INPUT_SOCKET"].endswith("text_input.sock"))
                self.assertLess(len(result["SNAILXR_TEXT_INPUT_SOCKET"].encode()), 108)

    def test_resolve_compat_file_prefers_state_override_and_rejects_symlink(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-compat-") as temporary:
            root = Path(temporary)
            profiles = root / "profiles"
            profiles.mkdir()
            override = profiles / "roblox_compatibility.json"
            override.write_text('{"schema_version":1,"profiles":[]}', encoding="utf-8")
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop("SNAILXR_ROBLOX_COMPAT_FILE", None)
                self.assertEqual(launcher.resolve_compat_file(state=root), override)
            override.unlink()
            target = root / "real.json"
            target.write_text("{}", encoding="utf-8")
            override.symlink_to(target)
            with self.assertRaises(launcher.LauncherError):
                launcher.resolve_compat_file(state=root)

    def test_setup_sober_skips_when_matching_build_is_already_active(self):
        build_id = SAMPLE_ID.split("-", 1)[1]
        info = {
            "elf_build_id": build_id,
            "base_apk": "/a",
            "split_apk": "/b",
            "upstream_profile": {"status": "supported", "version_code": 3222},
        }
        with patch.object(launcher, "inspect_sober_apks", return_value=info), \
             patch.object(launcher, "active_payload", return_value=(SAMPLE_ID, Path("/p"))), \
             patch.object(launcher, "_stage_apk_pair") as stage, \
             patch.object(launcher, "_stage_pinned_apks") as dl, \
             patch.object(launcher, "_run_canary") as canary:
            result = launcher.setup_sober(Path("/sober"), Path("/compat.json"), {}, [])
        self.assertEqual(result, SAMPLE_ID)
        stage.assert_not_called()
        dl.assert_not_called()
        canary.assert_not_called()

    def test_setup_sober_stages_and_approves_exact_sober_build(self):
        build_id = SAMPLE_ID.split("-", 1)[1]
        info = {
            "elf_build_id": build_id,
            "base_apk": "/a",
            "split_apk": "/b",
            "upstream_profile": {"status": "supported", "version_code": 3222},
        }
        with patch.object(launcher, "inspect_sober_apks", return_value=info), \
             patch.object(launcher, "active_payload", side_effect=launcher.LauncherError("none")), \
             patch.object(launcher, "_stage_apk_pair", return_value=SAMPLE_ID) as stage, \
             patch.object(launcher, "_stage_pinned_apks") as dl, \
             patch.object(launcher, "_run_canary") as canary:
            result = launcher.setup_sober(Path("/sober"), Path("/compat.json"), {}, [])
        self.assertEqual(result, SAMPLE_ID)
        stage.assert_called_once_with("/a", "/b", Path("/compat.json"), {})
        dl.assert_not_called()
        canary.assert_called_once_with(SAMPLE_ID, Path("/compat.json"), {}, [])

    def test_setup_roblox_falls_back_to_pinned_download_when_sober_missing_or_newer(self):
        build_id = SAMPLE_ID.split("-", 1)[1]
        pinned = {"version_name": "2.742.1059", "version_code": 3222, "elf_build_id": build_id}
        newer_sober = {
            "elf_build_id": "13370089d386084707905b264a71676e09fdd532",
            "base_apk": "/a",
            "split_apk": "/b",
            "upstream_profile": None,
        }
        with patch.object(launcher, "inspect_sober_apks", return_value=newer_sober), \
             patch.object(launcher, "_pinned_download_source", return_value=pinned), \
             patch.object(launcher, "active_payload", side_effect=launcher.LauncherError("none")), \
             patch.object(launcher, "_stage_pinned_apks", return_value=(pinned, SAMPLE_ID)) as dl, \
             patch.object(launcher, "_run_canary") as canary:
            result = launcher.setup_roblox(Path("/sober"), Path("/compat.json"), {}, [])
        self.assertEqual(result, SAMPLE_ID)
        dl.assert_called_once()
        canary.assert_called_once_with(SAMPLE_ID, Path("/compat.json"), {}, [])

    def test_download_verified_file_rejects_non_https_and_sha_mismatch(self):
        with tempfile.TemporaryDirectory(prefix="snailxr-dl-") as temporary:
            dest = Path(temporary) / "base.apk"
            with self.assertRaises(launcher.LauncherError):
                launcher._download_verified_file("http://example.com/a.apk", dest, "a" * 64)
            fake_payload = b"hello-roblox"
            good_sha = hashlib.sha256(fake_payload).hexdigest()
            def fake_curl(cmd, **_kwargs):
                Path(cmd[cmd.index("-o") + 1]).write_bytes(fake_payload)
                return type("R", (), {"returncode": 0, "stdout": "", "stderr": ""})()
            with patch.object(launcher.shutil, "which", return_value="/usr/bin/curl"), \
                 patch.object(launcher.subprocess, "run", side_effect=fake_curl):
                launcher._download_verified_file("https://example.com/a.apk", dest, good_sha, len(fake_payload))
                self.assertTrue(dest.is_file())
                with self.assertRaises(launcher.LauncherError):
                    launcher._download_verified_file("https://example.com/a.apk", dest, "0" * 64, len(fake_payload))
                self.assertFalse(dest.exists())

    def test_setup_parsers_accept_setup_roblox_and_setup_sober(self):
        self.assertEqual(launcher.parser().parse_args(["setup-sober"]).command, "setup-sober")
        self.assertEqual(launcher.parser().parse_args(["setup-roblox"]).command, "setup-roblox")


if __name__ == "__main__":
    unittest.main()

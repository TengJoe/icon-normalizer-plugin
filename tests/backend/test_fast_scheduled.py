"""Tests for the --scheduled zero-GI/PIL/NumPy fast path (fast-stamp.json)."""
from __future__ import annotations

import json
import os
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "backend"))

from harness import Sandbox, make_desktop  # noqa: E402
from icon_normalizer import control, gsettings, renderer_owner  # noqa: E402
from icon_normalizer.xdg import from_environment  # noqa: E402


class FastScheduledTests(unittest.TestCase):
    def setUp(self) -> None:
        self.box = Sandbox()
        self.addCleanup(self.box.close)
        self.box.base_icon("fixture-fast", 200)
        make_desktop(self.box.system_apps / "fast.desktop", "Fast App", "fixture-fast")
        renderer_owner.claim(self.box.state, "python")
        env = patch.dict(os.environ, self.box.env(), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.paths = from_environment()

    def _run(self) -> int:
        with (
            patch.object(control.service_control, "units_status", return_value={"automatic": "on"}),
            patch.object(control, "read_icon_theme_cli", return_value="DockNormalized"),
            patch.object(gsettings, "read_icon_theme_cli", return_value="DockNormalized"),
        ):
            return control._run_scheduled(self.paths)

    def test_fast_path_hits_without_building_engine_and_updates_check_time(self) -> None:
        self.assertEqual(self._run(), 0)
        stamp_path = self.box.state / "fast-stamp.json"
        self.assertTrue(stamp_path.is_file())
        first_status = control.op_status({}, None)
        time.sleep(0.01)

        with patch.object(control, "_build_engine", side_effect=AssertionError("should hit fast path")):
            self.assertEqual(self._run(), 0)
        second_status = control.op_status({}, None)
        self.assertNotEqual(first_status["last_check_at"], second_status["last_check_at"])
        self.assertEqual(first_status["last_apply_at"], second_status["last_apply_at"])

    def test_fast_path_invalidates_on_launcher_target_stray_or_expiry(self) -> None:
        self.assertEqual(self._run(), 0)
        stamp_path = self.box.state / "fast-stamp.json"

        # 1. Stray PNG in DockNormalized invalidates directory mtime
        stray = self.box.theme / "16x16" / "apps" / "stray-alien.png"
        stray.write_bytes(b"not-ours")
        with patch.object(control, "_build_engine", wraps=control._build_engine) as spy:
            self.assertEqual(self._run(), 0)
            self.assertEqual(spy.call_count, 1)
        self.assertFalse(stray.exists())

        # 2. New launcher invalidates launcher_sha
        make_desktop(self.box.system_apps / "second.desktop", "Second", "fixture-fast")
        with patch.object(control, "_build_engine", wraps=control._build_engine) as spy:
            self.assertEqual(self._run(), 0)
            self.assertEqual(spy.call_count, 1)

        # 3. Expired full_verify_at_unix (> 24h) triggers full pass
        stamp = json.loads(stamp_path.read_text())
        stamp["full_verify_at_unix"] = time.time() - 90000
        stamp_path.write_text(json.dumps(stamp))
        with patch.object(control, "_build_engine", wraps=control._build_engine) as spy:
            self.assertEqual(self._run(), 0)
            self.assertEqual(spy.call_count, 1)


if __name__ == "__main__":
    unittest.main()

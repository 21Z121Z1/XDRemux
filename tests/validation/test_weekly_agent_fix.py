#!/usr/bin/env python3
"""Unit tests for the opt-in weekly repair skeleton guardrails."""

from __future__ import annotations

import os
import unittest
from unittest import mock

from scripts.ci import weekly_agent_fix


class WeeklyAgentFixTests(unittest.TestCase):
    def test_validate_patch_blocks_sensitive_and_escape_paths(self) -> None:
        for path in (
            ".github/workflows/ci.yml",
            "scripts/ci/select_checks.py",
            "fixtures/motion-photo/samsung/heif-ultrahdr-01.heic",
            "Sources/XDRemuxAppleAdapter/main.swift",
            "models/person.onnx",
            "Cargo.lock",
            "Package.swift",
            "../outside.rs",
            "/etc/passwd",
            "crates/xdremux-runtime/src/../../.github/workflows/ci.yml",
            "notes.sh",
        ):
            patch = f"diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-a\n+b\n"
            ok, _, reason = weekly_agent_fix.validate_patch(patch)
            self.assertFalse(ok, f"{path} should be rejected ({reason})")

    def test_validate_patch_accepts_bounded_source_edit_and_rejects_symlinks_or_renames(self) -> None:
        good = (
            "diff --git a/crates/xdremux-engine/src/lib.rs b/crates/xdremux-engine/src/lib.rs\n"
            "--- a/crates/xdremux-engine/src/lib.rs\n"
            "+++ b/crates/xdremux-engine/src/lib.rs\n"
            "@@ -1 +1 @@\n-let a = 1;\n+let a = 2;\n"
        )
        ok, paths, reason = weekly_agent_fix.validate_patch(good)
        self.assertTrue(ok, reason)
        self.assertEqual(paths, ["crates/xdremux-engine/src/lib.rs"])

        symlink = good.replace("diff --git ", "new file mode 120000\ndiff --git ")
        self.assertFalse(weekly_agent_fix.validate_patch(symlink)[0])
        rename = "diff --git a/crates/a.rs b/crates/b.rs\nrename from crates/a.rs\nrename to crates/b.rs\n"
        self.assertFalse(weekly_agent_fix.validate_patch(rename)[0])

    def test_main_exits_without_api_call_when_green_or_pr_open(self) -> None:
        env = {
            "GITHUB_REPOSITORY": "21Z121Z1/XDRemux",
            "AGENT_API_BASE_URL": "https://example.invalid/v1",
            "AGENT_API_KEY": "test-key",
            "AGENT_MODEL": "cheap-model",
        }
        with mock.patch.dict(os.environ, env, clear=False), \
             mock.patch.object(weekly_agent_fix, "has_open_weekly_pr", return_value=True), \
             mock.patch.object(weekly_agent_fix, "call_openai_compatible") as call:
            self.assertEqual(weekly_agent_fix.main(), 0)
            call.assert_not_called()

        with mock.patch.dict(os.environ, env, clear=False), \
             mock.patch.object(weekly_agent_fix, "has_open_weekly_pr", return_value=False), \
             mock.patch.object(weekly_agent_fix, "find_latest_failed_main_run", return_value=None), \
             mock.patch.object(weekly_agent_fix, "call_openai_compatible") as call:
            self.assertEqual(weekly_agent_fix.main(), 0)
            call.assert_not_called()


if __name__ == "__main__":
    unittest.main()

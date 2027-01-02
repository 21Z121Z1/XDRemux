"""Regression tests for Texture native statistics hardening.

Note: The bounded EOF failure diagnostic for the Texture CI observer proxy now
lives and is unit-tested in `scripts/ci/rust/src/apple_checks.rs`
(`texture_statistics_eof_diagnostic_keeps_only_bounded_fields`).
"""

from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]
TEXTURE_STATISTICS = (
    ROOT / "Sources" / "XDTextureNative" / "statistics.m"
).read_text(encoding="utf-8")


class TextureNativeStatisticsHardeningTests(unittest.TestCase):
    def test_report_never_serializes_the_live_spi_person_stats_dictionary(self):
        # The private processor retains the dictionary passed through
        # setOutputPersonStats: and can finish updating it asynchronously.
        self.assertNotIn("report[@\"native_output_person_stats\"] = nativeStats",
                         TEXTURE_STATISTICS)
        self.assertIn("SnapshotStats(nativeStats, &snapshotRetries)",
                      TEXTURE_STATISTICS)
        self.assertIn(
            "report[@\"person_before_stats\"]=JSONCompatible(PersonDictionary(person))",
            TEXTURE_STATISTICS,
        )
        self.assertIn(
            "report[@\"normalized_person_with_stats\"] = JSONCompatible(PersonDictionary(normalized))",
            TEXTURE_STATISTICS,
        )

    def test_concurrent_container_mutation_is_bounded_and_attributed(self):
        for marker in (
            "was mutated while being enumerated",
            "attempt >= 31",
            "usleep(1000)",
            "transient_exceptions",
            "report[@\"last_operation\"]",
        ):
            self.assertIn(marker, TEXTURE_STATISTICS)
        # One whole-measurement retry, only for the framework's concurrent
        # container mutation; every completion invariant still gates output.
        self.assertIn("for (NSUInteger attempt = 0; attempt < 2; attempt++)",
                      TEXTURE_STATISTICS)
        self.assertIn(
            "![failure[@\"reason\"] containsString:@\"was mutated while being enumerated\"]",
            TEXTURE_STATISTICS,
        )

"""Portable tests for P0 Live Photo Styles paired benchmark & ablation math."""

import unittest

from scripts.apple.benchmark_live_photo_styles import (
    EDIT_MATRIX,
    Layer1MetadataDiff,
    compare_render_frames,
    evaluate_stage1_scorecard,
    ev_delta,
    hlg_code10_to_linear,
    slider_response_magnitude,
)


def make_render_payload(luma_code: int, uv_code: int, candidates_active: int) -> dict:
    frames = []
    for i in range(6):
        frames.append(
            {
                "pts": [i * 20, 600],
                "shadow": float(luma_code),
                "max": luma_code + 50,
                "lumaMean": float(luma_code),
                "lumaP50": luma_code,
                "lumaP99": luma_code + 40,
                "above721": 0.0,
                "transfer": "ITU_R_2100_HLG",
                "primaries": "ITU_R_2020",
                "y": [luma_code] * 16,
                "uv": [uv_code] * 32,
            }
        )
    return {
        "frames": frames,
        "semanticStyleCandidates": {
            "hooked": True,
            "windows": 6,
            "windowsWithCandidates": candidates_active,
        },
    }


class LivePhotoStylesBenchmarkTests(unittest.TestCase):
    def test_edit_matrix_covers_required_controls(self) -> None:
        names = {case["name"] for case in EDIT_MATRIX}
        for required in (
            "styles_off",
            "neutral",
            "tone_-1.00",
            "tone_+1.00",
            "color_-1.00",
            "color_+1.00",
            "intensity_0.0",
            "intensity_0.5",
            "intensity_1.0",
            "texture_standard",
            "texture_glowy",
            "combo_tone_color_glowy",
        ):
            self.assertIn(required, names)

    def test_hlg_code_to_linear_is_monotone_and_positive(self) -> None:
        values = [hlg_code10_to_linear(c) for c in (64, 256, 502, 721, 940)]
        self.assertEqual(values[0], 0.0)
        self.assertTrue(all(a < b for a, b in zip(values, values[1:])))
        self.assertAlmostEqual(values[-1], 1.0, places=3)

    def test_identical_native_and_candidate_passes_all_stage1_targets(self) -> None:
        native = make_render_payload(400, 512, candidates_active=6)
        candidate = make_render_payload(400, 512, candidates_active=6)
        comp = compare_render_frames("neutral", native, candidate)
        self.assertAlmostEqual(comp.luma_grid_mae_ev, 0.0, places=6)
        self.assertAlmostEqual(comp.highlight_p99_delta_ev, 0.0, places=6)
        self.assertEqual(comp.candidate_windows_active, 6)

        layer1 = Layer1MetadataDiff(
            native_frames=6,
            candidate_frames=6,
            native_aux_tags=["a"],
            candidate_aux_tags=["a"],
            native_distinct_key3=6,
            candidate_distinct_key3=6,
            native_distinct_key4=1,
            candidate_distinct_key4=1,
            native_distinct_key_h=1,
            candidate_distinct_key_h=1,
            native_key4_range=[9.8, 9.8],
            candidate_key4_range=[9.8, 9.8],
            native_key_h_range=[0.5, 0.5],
            candidate_key_h_range=[0.5, 0.5],
            primary_video_exact=True,
            primary_audio_exact=True,
            pts_exact=True,
        )
        card = evaluate_stage1_scorecard(layer1, {"neutral": comp}, 0.02, 0.03, 0.04)
        self.assertTrue(all(card.checks.values()), card.checks)

    def test_missing_candidates_and_large_ev_shift_fail_stage1_scorecard(self) -> None:
        native = make_render_payload(500, 512, candidates_active=6)
        candidate = make_render_payload(350, 540, candidates_active=0)
        comp = compare_render_frames("neutral", native, candidate)
        self.assertGreater(comp.luma_grid_mae_ev, 0.5)
        self.assertGreater(comp.chroma_grid_rmse, 20.0)
        layer1 = Layer1MetadataDiff(
            native_frames=6,
            candidate_frames=6,
            native_aux_tags=[],
            candidate_aux_tags=[],
            native_distinct_key3=6,
            candidate_distinct_key3=1,
            native_distinct_key4=1,
            candidate_distinct_key4=1,
            native_distinct_key_h=1,
            candidate_distinct_key_h=1,
            native_key4_range=None,
            candidate_key4_range=None,
            native_key_h_range=None,
            candidate_key_h_range=None,
            primary_video_exact=True,
            primary_audio_exact=True,
            pts_exact=True,
        )
        card = evaluate_stage1_scorecard(layer1, {"neutral": comp}, 0.25, 0.05, 0.20)
        self.assertFalse(card.checks["scene_lowfreq_mae_ev"])
        self.assertFalse(card.checks["semantic_candidates_active"])
        self.assertFalse(card.checks["tone_response_rel_error"])
        self.assertFalse(card.checks["cover_video_boundary_ev"])

    def test_slider_response_magnitude_and_ev_delta(self) -> None:
        pos = make_render_payload(440, 520, 6)["frames"]
        neg = make_render_payload(400, 500, 6)["frames"]
        self.assertAlmostEqual(slider_response_magnitude(pos, neg, "y"), 40.0, places=6)
        self.assertAlmostEqual(slider_response_magnitude(pos, neg, "uv"), 20.0, places=6)
        self.assertAlmostEqual(ev_delta(2.0, 1.0), 1.0, places=6)


if __name__ == "__main__":
    unittest.main()

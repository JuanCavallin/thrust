"""python -m unittest discover -s tools/planner-rl -p "test_*.py" """

import json
import unittest

from speedup import price_factor, rework_minutes

TIERS = {"cheap": {"model": "claude-sonnet-5-6"}}


def plan(*tasks):
    return json.dumps({"tasks": [{"tier": tier, "estimate": {"mode": mode}} for tier, mode in tasks]})


class PriceFactor(unittest.TestCase):
    def test_mapped_tier_is_priced_by_its_share_of_the_estimate(self):
        # 30 of 40 minutes on Sonnet (half Opus's price), the rest on the solo model.
        factor = price_factor(plan(("cheap", 30), ("standard", 10)), TIERS, "claude-opus-5-6")
        self.assertAlmostEqual(factor, 0.625)

    def test_no_mapping_costs_the_same_as_the_solo_model(self):
        self.assertEqual(price_factor(plan(("cheap", 5)), {}, "claude-opus-5-6"), 1.0)

    def test_fenced_completion_and_aliases_are_read(self):
        fenced = "```json\n" + plan(("cheap", 5)) + "\n```"
        self.assertEqual(price_factor(fenced, {"cheap": {"model": "sonnet"}}, "opus"), 0.5)

    def test_unknown_model_is_an_error_not_a_free_task(self):
        with self.assertRaises(KeyError):
            price_factor(plan(("cheap", 5)), {"cheap": {"model": "mystery"}}, "opus")


class Rework(unittest.TestCase):
    def test_reported_rework_is_used_as_is(self):
        self.assertEqual(rework_minutes({"costVersion": 2, "taxMinutes": 4.36, "reworkMinutes": 3.0}, 2), 3.0)
        self.assertEqual(rework_minutes({"costVersion": 2, "taxMinutes": 1.36, "reworkMinutes": 0.0}, 2), 0.0)

    def test_older_rows_take_off_the_spin_up_they_were_scored_with(self):
        self.assertEqual(rework_minutes({"taxMinutes": 4.0}, 2), 3.0)
        self.assertEqual(rework_minutes({"taxMinutes": 1.0}, 2), 0.0)


if __name__ == "__main__":
    unittest.main()

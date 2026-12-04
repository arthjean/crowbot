import unittest

from stats import maximum, mean


class StatsTest(unittest.TestCase):
    def test_mean(self):
        self.assertEqual(mean([2, 4, 6]), 4)

    def test_mean_of_one_value(self):
        self.assertEqual(mean([5]), 5)

    def test_maximum(self):
        self.assertEqual(maximum([3, 9, 1]), 9)


if __name__ == "__main__":
    unittest.main()

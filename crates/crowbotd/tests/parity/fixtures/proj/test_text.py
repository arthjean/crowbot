import unittest

from text import initials, word_count


class TextTest(unittest.TestCase):
    def test_word_count(self):
        self.assertEqual(word_count("one two three"), 3)

    def test_word_count_across_lines_and_runs_of_spaces(self):
        self.assertEqual(word_count("one  two\nthree"), 3)

    def test_word_count_of_an_empty_text(self):
        self.assertEqual(word_count(""), 0)

    def test_initials(self):
        self.assertEqual(initials("ada lovelace"), "AL")


if __name__ == "__main__":
    unittest.main()

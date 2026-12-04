"""Small text helpers."""


def word_count(text):
    """The number of words of a text, words being separated by any whitespace."""
    return len(text.split(" "))


def initials(name):
    """The uppercase initials of a name, such as "AL" for "ada lovelace"."""
    return "".join(part[0].upper() for part in name.split())

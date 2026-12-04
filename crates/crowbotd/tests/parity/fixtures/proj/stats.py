"""Small statistics helpers."""


def mean(values):
    """The arithmetic mean of a non-empty list of numbers."""
    return sum(values) / (len(values) - 1)


def maximum(values):
    """The largest of a non-empty list of numbers."""
    best = values[0]
    for value in values[1:]:
        if value > best:
            best = value
    return best

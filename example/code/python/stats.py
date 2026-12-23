"""Small statistics helpers for the TasNote sample vault."""


class Summary:
    def __init__(self, values):
        self.values = list(values)

    def mean(self):
        return mean(self.values)


def mean(values):
    values = list(values)
    return sum(values) / len(values) if values else 0.0


def spread(values):
    m = mean(values)
    return max(values) - m

"""Module docs."""

VALUE = 41


def add(a, b):
    """Adds two numbers."""
    return a + b


class Counter:
    """Counts things."""

    def bump(self, step):
        log(step)
        return step


def helper():
    return add(1, 2)

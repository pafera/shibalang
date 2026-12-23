"""Functions with the annotations `import python` reads."""


def add(a: int, b: int) -> int:
    return a + b


def scale(x: float) -> float:
    return x * 2.0


def label(name: str) -> str:
    return "hi " + name


def nothing() -> None:
    return None


def boom(x: float) -> float:
    raise ValueError("boom")


def length(text: str) -> int:
    return len(text)


def echo(text: str) -> str:
    return text

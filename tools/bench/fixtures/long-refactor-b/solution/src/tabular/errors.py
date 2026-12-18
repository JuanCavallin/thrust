"""The typed errors of tabular: every one is a TabularError."""


class TabularError(Exception):
    """Base of every tabular error."""


class ParseError(TabularError):
    def __init__(self, fmt: str, line: int | None, message: str):
        self.format, self.line, self.message = fmt, line, message
        super().__init__(f"{fmt} line {line}: {message}" if line is not None else f"{fmt}: {message}")


class WriteError(TabularError):
    def __init__(self, fmt: str, message: str):
        self.format, self.message = fmt, message
        super().__init__(f"{fmt}: {message}")


class UnknownFormatError(TabularError):
    def __init__(self, name: str):
        self.name = name
        super().__init__(f"unknown format {name}")


class UnknownOpError(TabularError):
    def __init__(self, name: str):
        self.name = name
        super().__init__(f"unknown op {name}")


class TransformError(TabularError):
    def __init__(self, op: str, message: str):
        self.op, self.message = op, message
        super().__init__(f"{op}: {message}")


class SchemaError(TabularError):
    def __init__(self, problems: list[str]):
        self.problems = list(problems)
        super().__init__("schema: " + "; ".join(self.problems))


class RegistryError(TabularError):
    pass


class PluginError(TabularError):
    def __init__(self, module: str, reason: str):
        self.module, self.reason = module, reason
        super().__init__(f"plugin {module}: {reason}")

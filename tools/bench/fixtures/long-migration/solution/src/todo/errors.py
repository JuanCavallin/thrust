"""Errors of the board file. Each is a ValueError, so the CLI reports it."""


class StoreError(ValueError):
    pass


class UnsupportedVersionError(StoreError):
    def __init__(self, version):
        self.version = version
        super().__init__(f"unsupported version {version!r}")


class MigrationError(StoreError):
    def __init__(self, task_id, reason: str):
        self.task_id = task_id
        super().__init__(f"task {task_id}: {reason}" if task_id is not None else reason)

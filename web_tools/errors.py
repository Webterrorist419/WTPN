"""Actionable Web operation failures; unknown internal failures belong to the platform."""
from __future__ import annotations

class WebSourceError(ValueError):
    def __init__(self, code, message, *, file=None, line=None, next_action='Correct the indicated working file and build again.'):
        super().__init__(message)
        self.code, self.file, self.line, self.next_action = code, file, line, next_action


class WebPlatformError(RuntimeError):
    pass


class CompilerEnvironmentError(WebPlatformError):
    """A known compiler prerequisite failure with a safe, administrator-facing cause."""

"""
Shared fixtures for running the ``photography`` CLI as a black box.

The tests run whatever ``photography`` executable is installed alongside the
running Python interpreter (or the one at ``$PHOTOGRAPHY_BIN``), so they test
the real CLI, whatever language it happens to be implemented in.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import os
import shutil
import subprocess
import sys

import pytest


def _executable() -> str:
    from_env = os.environ.get("PHOTOGRAPHY_BIN")
    if from_env:
        return from_env
    found = shutil.which("photography", path=Path(sys.executable).parent)
    if found is None:
        found = shutil.which("photography")
    if found is None:
        pytest.exit("Couldn't find a `photography` executable to test.")
    return found


def tree(directory: Path) -> dict[str, bytes | None]:
    """
    Contents of all files (and empty directories) below the given one.

    We include empty directories in order to notice when we create one and
    don't populate it with anything. They have a trailing slash and None as
    their contents.
    """
    if not directory.exists():
        return {}
    result: dict[str, bytes | None] = {}
    for each in sorted(directory.rglob("*")):
        relative = each.relative_to(directory).as_posix()
        if each.is_symlink():
            result[relative] = f"symlink -> {each.readlink()}".encode()
        elif each.is_file():
            result[relative] = each.read_bytes()
        elif not any(each.iterdir()):
            result[f"{relative}/"] = None
    return result


@dataclass
class Workspace:
    """
    A new media directory, a library, and a (not yet existing) quarantine.
    """

    root: Path
    executable: str

    @property
    def new(self) -> Path:
        return self.root / "new"

    @property
    def library(self) -> Path:
        return self.root / "library"

    @property
    def quarantine(self) -> Path:
        return self.root / "quarantine"

    def run(
        self,
        *args: object,
        succeed: bool | None = True,
        cwd: Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        """
        Run the CLI, by default checking it succeeds (False checks failure).
        """
        result = subprocess.run(
            [self.executable, *(str(arg) for arg in args)],
            capture_output=True,
            text=True,
            check=False,
            cwd=self.root if cwd is None else cwd,
        )
        if succeed is not None and (result.returncode == 0) != succeed:
            pytest.fail(
                f"Expected {'success' if succeed else 'failure'} but got "
                f"exit code {result.returncode}.\n"
                f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
            )
        return result

    def import_(self, *args: object, succeed: bool | None = True):
        return self.run(
            "import",
            "--quarantine-into",
            self.quarantine,
            *args,
            self.new,
            self.library,
            succeed=succeed,
        )

    def cull(self, *args: object, succeed: bool | None = True):
        return self.run(
            "cull",
            "--quarantine-into",
            self.quarantine,
            *args,
            self.new,
            self.library,
            succeed=succeed,
        )

    def state(self) -> dict[str, dict[str, bytes | None]]:
        return {
            "new": tree(self.new),
            "library": tree(self.library),
            "quarantine": tree(self.quarantine),
        }


@pytest.fixture(scope="session")
def executable() -> str:
    return _executable()


@pytest.fixture
def workspace(tmp_path: Path, executable: str) -> Workspace:
    workspace = Workspace(root=tmp_path, executable=executable)
    workspace.new.mkdir()
    workspace.library.mkdir()
    return workspace

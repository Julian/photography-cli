from pathlib import Path
from tempfile import NamedTemporaryFile, TemporaryDirectory
import subprocess

import nox

ROOT = Path(__file__).parent
PYPROJECT = ROOT / "pyproject.toml"
TESTS = ROOT / "tests"

PYTHON = "3.13"

nox.options.default_venv_backend = "uv"
nox.options.sessions = []


def session(default=True, python=PYTHON, **kwargs):  # noqa: D103
    def _session(fn):
        if default:
            nox.options.sessions.append(kwargs.get("name", fn.__name__))
        return nox.session(python=python, **kwargs)(fn)

    return _session


@session()
def tests(session):
    """
    Run the (black box) test suite against the CLI.
    """
    session.run_install(
        "uv",
        "sync",
        f"--python={session.virtualenv.location}",
        env={"UV_PROJECT_ENVIRONMENT": session.virtualenv.location},
    )
    session.run("pytest", *session.posargs, TESTS)


@session(python=False)
def rust(session):
    """
    Lint and run the Rust unit tests.
    """
    session.run("cargo", "fmt", "--check", external=True)
    session.run(
        "cargo",
        "clippy",
        "--all-targets",
        "--locked",
        "--",
        "--deny=warnings",
        external=True,
    )
    session.run("cargo", "test", "--locked", external=True)


@session()
def audit(session):
    """
    Audit Python (i.e. test suite) dependencies for vulnerabilities.

    (Rust dependencies are audited by ``cargo audit`` in CI.)
    """
    session.install("pip-audit")
    with NamedTemporaryFile() as tmpfile:
        subprocess.run(  # noqa: S603
            [  # noqa: S607
                "uv",
                "export",
                "--frozen",
                "--no-emit-project",
                "--no-hashes",
                "--format=requirements-txt",
                f"--output-file={tmpfile.name}",
            ],
            cwd=ROOT,
            check=True,
            stdout=subprocess.DEVNULL,
        )
        session.run(
            "python",
            "-m",
            "pip_audit",
            "--disable-pip",
            "--no-deps",
            "-r",
            tmpfile.name,
        )


@session(tags=["build"])
def build(session):
    """
    Build a distribution suitable for PyPI and check its validity.
    """
    session.install("build[uv]", "twine")
    with TemporaryDirectory() as tmpdir:
        session.run(
            "pyproject-build",
            "--installer=uv",
            ROOT,
            "--outdir",
            tmpdir,
        )
        session.run("twine", "check", "--strict", tmpdir + "/*")


@session(tags=["style"])
def style(session):
    """
    Check for coding style.
    """
    session.install("ruff")
    session.run("ruff", "check", ROOT)

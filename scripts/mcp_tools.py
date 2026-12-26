"""Installs the official MCP test tools, for scripts/tui and scripts/mcp-conformance."""

import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PINNED = REPO / "scripts" / "mcp"
INSTALLED = REPO / "target" / "mcp"
PACKAGES = INSTALLED / "node_modules" / "@modelcontextprotocol"

EVERYTHING = PACKAGES / "server-everything" / "dist" / "index.js"
CONFORMANCE = PACKAGES / "conformance" / "dist" / "index.js"


def install():
    """Downloads the pinned versions unless they are already there."""
    lock = (PINNED / "package-lock.json").read_bytes()
    marker = INSTALLED / "installed"
    if marker.exists() and marker.read_bytes() == lock:
        return
    if not shutil.which("npm"):
        sys.exit("Node.js and npm are needed for the MCP test tools")
    print("Installing the MCP test tools in target/mcp", file=sys.stderr)
    INSTALLED.mkdir(parents=True, exist_ok=True)
    marker.unlink(missing_ok=True)
    for name in ("package.json", "package-lock.json"):
        shutil.copy(PINNED / name, INSTALLED)
    command = ["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", "--loglevel=error"]
    if subprocess.run(command, cwd=INSTALLED, stdout=sys.stderr).returncode != 0:
        sys.exit("the MCP test tools couldn't be installed")
    marker.write_bytes(lock)

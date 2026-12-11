"""Run one Cargo test executable with an empty user profile and scratch directory."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

with tempfile.TemporaryDirectory(prefix="ugli-test-") as directory:
    base = Path(directory)
    home = base / "home"
    scratch = base / "tmp"
    home.mkdir()
    scratch.mkdir()
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home),
               TMPDIR=str(scratch), TEMP=str(scratch), TMP=str(scratch),
               XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"),
               XDG_CACHE_HOME=str(home / "cache"), APPDATA=str(home / "roaming"),
               LOCALAPPDATA=str(home / "local"))
    try:
        result = subprocess.run(sys.argv[1:], env=env, timeout=600)
    except subprocess.TimeoutExpired:
        sys.exit(f"{Path(sys.argv[1]).name} timed out after 10 minutes")
    sys.exit(result.returncode)

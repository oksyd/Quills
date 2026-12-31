#!/usr/bin/env python3
"""Check public source files or explicit release files without logging matched data."""
import gzip
import os
from pathlib import Path
import re
import subprocess
import sys


def public_files():
    def listed(*args):
        output = subprocess.check_output(["git", "ls-files", "-z", *args])
        return [Path(os.fsdecode(name)) for name in output.split(b"\0") if name]

    if listed("--cached", "--ignored", "--exclude-standard"):
        sys.exit("Ignored files are tracked. Review the Git index before publishing.")
    return listed("--cached", "--others", "--exclude-standard")


def check(path, roots):
    if path.is_symlink():
        return "symbolic link"
    if not path.is_file():
        return "file missing from checkout"
    data = path.read_bytes()
    if path.suffix == ".gz":
        data = gzip.decompress(data)
    if any(prefix in data for prefix in roots):
        return "local directory"
    if re.search(rb"/(?:home|Users)/[^/\s]+/|[A-Za-z]:[\\/]+Users[\\/]+[^\\/\s]+[\\/]", data):
        return "user profile path"
    if re.search(rb"/(?:registry/src|\.rustup/toolchains)/", data):
        return "unmapped build path"
    if re.search(rb"https?://[^/\s]+@github\.com[/:]", data):
        return "credentials in GitHub URL"
    if re.search(rb"(?:github_pat_|gh[pousr]_)[A-Za-z0-9_]{20,}", data):
        return "GitHub token"
    if re.search(rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----", data):
        return "private key"
    return None


def main():
    # Single-component roots such as /root also occur in standard D-Bus paths.
    roots = [os.fsencode(p) + b"/" for p in (Path.cwd(), Path.home()) if len(p.parts) > 2]
    files = [Path(arg) for arg in sys.argv[1:]] or public_files()
    failed = False
    for path in files:
        if reason := check(path, roots):
            label = path.name if path.is_absolute() else path
            print(f"Privacy check failed in {label} ({reason})", file=sys.stderr)
            failed = True
    if failed:
        sys.exit(1)
    print(f"Privacy check passed for {len(files)} files.")


if __name__ == "__main__":
    main()

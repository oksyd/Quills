#!/usr/bin/env python3
"""Keyboard input in Firefox, Chromium and VS Code on a disposable X11 session."""
import argparse
import contextlib
import ctypes as ct
import errno
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from xml.sax.saxutils import escape

# No page script writes to a control. Report DOM values to xdotool via the window title.
PAGE = """<!doctype html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'">
<input autofocus><textarea></textarea><div contenteditable="true"></div>
<script>
const fields = [...document.querySelectorAll("input,textarea,div")];
const ends = fields.map(() => []);
function report(event) {
  const focus = document.hasFocus() ? fields.indexOf(document.activeElement) : -1;
  if (event?.type === "compositionend") ends[fields.indexOf(event.target)].push(event.data);
  // Firefox truncates long tab titles. Report each committed string only
  // once, and include the DOM value whenever it differs from those events.
  const values = fields.map((e, i) => {
    const value = e.value ?? e.textContent;
    return value === ends[i].join("") ? null : value;
  });
  document.title = "QuillsTest-" + JSON.stringify([focus, values, ends, window.devicePixelRatio]) + "-done";
}
for (const type of ["input", "focusin", "focusout", "compositionend", "compositionstart"])
  document.addEventListener(type, report);
window.addEventListener("focus", () => requestAnimationFrame(() => report()));
window.addEventListener("blur", () => report());
report();
</script>"""


def run(*cmd):
    return sp.check_output(cmd, text=True, timeout=8).strip()


def wait(label, probe, seconds=10):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = probe()
        if result:
            return result
        time.sleep(.08)
    raise RuntimeError("timeout: " + label)


@contextlib.contextmanager
def child(*args):
    process = sp.Popen(args, start_new_session=True)
    try:
        yield process
    finally:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=4)
        except sp.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()


def browser_command(options, root, page):
    profile = root / "profile"
    profile.mkdir()
    if options.browser == "firefox":
        exe = shutil.which("firefox-esr") or "firefox"
        settings = {
            "layout.css.devPixelsPerPx": str(options.scale),
            "browser.shell.checkDefaultBrowser": False,
            "browser.startup.homepage_override.mstone": "ignore",
            "browser.aboutwelcome.enabled": False,
            # Use Firefox's automation preferences for this disposable profile.
            "browser.preonboarding.enabled": False,
            "termsofuse.bypassNotification": True,
            "browser.startup.firstrunSkipsHomepage": True,
            "datareporting.policy.dataSubmissionEnabled": False,
            "network.captive-portal-service.enabled": False,
            "network.connectivity-service.enabled": False,
        }
        (profile / "user.js").write_text("".join(
            f'user_pref("{key}", {json.dumps(value)});\n' for key, value in settings.items()))
        return [exe, "--no-remote", "--profile", profile, page]
    return ["chromium", f"--user-data-dir={profile}", "--ozone-platform=x11",
            "--gtk-version=3", "--no-first-run", "--no-default-browser-check",
            "--disable-dev-shm-usage", "--disable-background-networking",
            "--disable-component-update", "--disable-sync", "--password-store=basic",
            f"--force-device-scale-factor={options.scale}",
            *(["--no-sandbox"] if options.no_sandbox else []), page]


def exercise(browser, scale, focus_ms):
    def find_window():
        if browser.poll() is not None:
            raise RuntimeError(f"browser exited with {browser.returncode}")
        windows = sp.run(["xdotool", "search", "--onlyvisible", "--name", "QuillsTest-"],
                         capture_output=True, text=True, timeout=3).stdout.splitlines()
        return windows and windows[0]

    window = wait("local tab", find_window, 30)
    run("xdotool", "windowfocus", "--sync", window)

    def snapshot():
        title = run("xdotool", "getwindowname", window)
        match = re.search(r"QuillsTest-(.*?)-done", title)
        if not match:
            raise RuntimeError(f"no local tab: {title!r}")
        focus, values, ends, ratio = json.loads(match[1])
        for index, value in enumerate(values):
            if value is None:
                values[index] = "".join(ends[index])
        return [focus, values, ends, ratio]

    def keys(*names):
        run("xdotool", "key", "--delay", "55", *names)

    def check(index, current, committed):
        target = [index, current, committed, scale]
        try:
            wait("DOM state", lambda: snapshot() == target, 5)
        except RuntimeError as error:
            raise RuntimeError(f"expected {target!r}, got {snapshot()!r}") from error

    # The page can acquire focus before the browser has attached its GTK IM context.
    check(0, ["", "", ""], [[], [], []])
    time.sleep(focus_ms / 1000)
    if run("ibus", "engine") != "quills":
        raise RuntimeError("quills engine is not active")
    values = ["", "", ""]
    ends = [[], [], []]
    for index, (pinyin, preview, answer) in enumerate([
            ("nihao", "ni hao", "你好"),
            ("woqubasha", "wo qu ba sha", "我去巴刹"),
            ("maicai", "mai cai", "买菜")]):
        if index:
            keys("Tab")
        check(index, values, ends)
        keys(*pinyin)
        values[index] = preview
        check(index, values, ends)
        if index == 1:
            keys("3")
            values[index] = "我去ba sha"
            check(index, values, ends)
            keys("Home", "BackSpace")
            values[index] = preview
            check(index, values, ends)
            keys("3", "Home", "Right", "Right", "apostrophe")
            values[index] = "我去ba'sha"
            check(index, values, ends)
        keys("space")
        values[index] = answer
        ends[index] = [answer]
        check(index, values, ends)
    # A literal segment and a syllable edit must each end exactly once.
    keys(*"user", "shift+Return", "1", "Return")
    values[2] += "user1"
    ends[2].append("user1")
    check(2, values, ends)
    keys(*"nihao", "shift+Up", "shift+Delete", "space")
    values[2] += "你"
    ends[2].append("你")
    check(2, values, ends)
    # Only the preview scrolls. The browser must get the entire identifier.
    digits = "0123456789" * 10
    keys(*"user", "shift+Return", *digits, "Return")
    values[2] += "user" + digits
    ends[2].append("user" + digits)
    time.sleep(.4)
    check(2, values, ends)
    print("DOM [focus, text, compositionend, devicePixelRatio]", snapshot(), flush=True)


def code_command(options, root):
    profile = root / "profile"
    settings = profile / "User/settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text(json.dumps({
        "telemetry.telemetryLevel": "off",
        "update.mode": "none",
        "workbench.startupEditor": "none",
        "workbench.tips.enabled": False,
        "chat.disableAIFeatures": True,
        "files.insertFinalNewline": False,
    }))
    file = root / "quills-test.txt"
    file.write_text("")
    return ["code", "--user-data-dir", str(profile), "--extensions-dir", str(root / "extensions"),
            "--new-window", "--wait", "--disable-extensions", "--disable-gpu", "--skip-welcome",
            "--skip-release-notes", "--ozone-platform=x11", "--gtk-version=3",
            f"--force-device-scale-factor={options.scale}",
            *(["--no-sandbox"] if options.no_sandbox else []), str(file)]


def exercise_code(root, focus_ms):
    window = wait("editor window", lambda: sp.run(
        ["xdotool", "search", "--onlyvisible", "--name", "quills-test[.]txt"],
        text=True, capture_output=True, timeout=3).stdout.strip().splitlines(), 35)[0]
    run("xdotool", "windowfocus", "--sync", window)
    time.sleep(focus_ms / 1000)
    file = root / "quills-test.txt"
    if run("ibus", "engine") != "quills":
        raise RuntimeError("quills engine is not active")
    for keys, expected in [
        ([*"nihao", "space"], "你好"),
        ([*"woqubasha3", "Home", "BackSpace", "3", "Home", "Right", "Right",
          "apostrophe", "space"], "你好我去巴刹"),
        ([*"maicai", "space"], "你好我去巴刹买菜"),
    ]:
        run("xdotool", "key", "--delay", "55", *keys, "ctrl+s")
        try:
            wait("saved text", lambda: file.read_text() == expected, 5)
        except RuntimeError as error:
            raise RuntimeError(f"expected {expected!r}, got {file.read_text()!r}") from error
    print("Saved", file.read_text(), flush=True)


def local_only():
    # Apply only inside the isolated test worker, including all descendants.
    # Deny IP sockets but keep AF_UNIX for X11 and D-Bus.
    class Compare(ct.Structure):
        _fields_ = [("arg", ct.c_uint), ("op", ct.c_uint),
                    ("a", ct.c_uint64), ("b", ct.c_uint64)]

    lib = ct.CDLL("libseccomp.so.2")
    lib.seccomp_init.restype = ct.c_void_p
    ctx = ct.c_void_p(lib.seccomp_init(0x7fff0000))  # SCMP_ACT_ALLOW
    syscall = lib.seccomp_syscall_resolve_name(b"socket")
    if not ctx or syscall < 0:
        raise RuntimeError("cannot prepare local-only network policy")
    try:
        for domain in (socket.AF_INET, socket.AF_INET6):
            arg = Compare(0, 4, domain, 0)  # SCMP_CMP_EQ
            if lib.seccomp_rule_add_array(ctx, 0x50000 | errno.EPERM, syscall, 1, ct.byref(arg)):
                raise RuntimeError("failed to deny IP socket")
        if lib.seccomp_load(ctx):
            raise RuntimeError("cannot enforce local-only network policy")
    finally:
        lib.seccomp_release(ctx)


def worker(options):
    local_only()
    root = Path.cwd()
    (root / "share").mkdir()
    (root / "share/quills").symlink_to(options.resources)
    (root / "config/quills").mkdir(parents=True)
    (root / "config/quills/config.toml").write_text("learning = false\n")
    (root / "components").mkdir()
    xml = (options.repo / "packaging/linux/quills.xml").read_text()
    if "<exec>/usr/bin/quills service</exec>" not in xml:
        raise RuntimeError("unexpected component command")
    command = escape(shlex.quote(str(options.binary)))
    (root / "components/quills.xml").write_text(xml.replace("/usr/bin/quills", command))
    (root / "bus.conf").write_text(f"""<busconfig><type>session</type>
      <listen>{escape(os.environ["DBUS_SESSION_BUS_ADDRESS"])}</listen>
      <auth>EXTERNAL</auth><apparmor mode="disabled"/>
      <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
      <allow own="*"/></policy></busconfig>""")
    page = root / "index.html"
    page.write_text(PAGE)
    code = options.browser == "code"
    cmd = code_command(options, root) if code else browser_command(options, root, page.as_uri())
    print(run(cmd[0], "--version"), run("ibus", "version"), os.environ["DISPLAY"],
          f"focus-ms={options.focus_ms} no-sandbox={options.no_sandbox}", flush=True)
    with contextlib.ExitStack() as stack:
        stack.enter_context(child("dbus-daemon", "--nofork", "--config-file=bus.conf"))
        wait("D-Bus", (root / "session").is_socket)
        stack.enter_context(child("ibus-daemon", "--single", "--cache=none", "--emoji-extension=disable",
                                  "--address=" + os.environ["IBUS_ADDRESS"]))
        wait("IBus", (root / "ibus").is_socket)
        time.sleep(.3)
        run("ibus", "engine", "quills")
        browser = stack.enter_context(child(*cmd))
        if code:
            exercise_code(root, options.focus_ms)
        else:
            exercise(browser, options.scale, options.focus_ms)


def main():
    if os.geteuid() == 0:
        sys.exit("use an unprivileged test account")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser", choices=["firefox", "chromium", "code"])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--resources", type=Path)
    parser.add_argument("--no-sandbox", action="store_true",
                        help="Chromium or VS Code in a disposable Docker container only")
    parser.add_argument("--scale", type=float, choices=[1, 1.5, 2], default=1.0)
    parser.add_argument("--focus-ms", type=int, default=750, help="wait after initial document focus")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.no_sandbox and (args.browser == "firefox" or not Path("/.dockerenv").exists()):
        parser.error("--no-sandbox is only for Chromium or VS Code in disposable Docker containers")
    if args.focus_ms < 0:
        parser.error("negative focus delay")
    if args.worker:
        if os.getenv("QUILLS_XVFB_WORKER") != str(Path.cwd()):
            parser.error("internal invocation only")
        return worker(args)
    repo = args.repo.resolve(strict=True)
    binary = (args.binary or repo / "target/release/quills").resolve(strict=True)
    resources = (args.resources or repo / "resources").resolve(strict=True)
    for file in ("dictionaries/base.qd", "models/zh.qlm"):
        if not (resources / file).is_file():
            parser.error(f"missing {resources / file}")
    if ct.CDLL(None).prctl(36, 1, 0, 0, 0):  # PR_SET_CHILD_SUBREAPER
        raise RuntimeError("cannot reap browser descendants")
    with tempfile.TemporaryDirectory(prefix="web-") as tmp:
        root = Path(tmp).resolve()
        env = dict(QUILLS_XVFB_WORKER=str(root), PATH="/usr/bin:/bin", HOME=str(root),
                   TMPDIR=str(root), LANG="C.UTF-8",
                   XDG_RUNTIME_DIR=str(root), XDG_DATA_HOME=f"{root}/data",
                   XDG_CONFIG_HOME=f"{root}/config", XDG_CACHE_HOME=f"{root}/cache",
                   XDG_STATE_HOME=f"{root}/state", XDG_DATA_DIRS=f"{root}/share:/usr/share",
                   DBUS_SESSION_BUS_ADDRESS=f"unix:path={root}/session",
                   DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={root}/missing",
                   IBUS_COMPONENT_PATH=f"{root}/components", IBUS_ADDRESS=f"unix:path={root}/ibus",
                   GDK_BACKEND="x11", GTK_IM_MODULE="ibus", XMODIFIERS="@im=ibus", NO_AT_BRIDGE="1")
        proc = sp.run(["xvfb-run", "-a", "-s", "-screen 0 1920x1080x24", sys.executable,
                       Path(__file__).resolve(), "--worker", args.browser, "--repo", repo,
                       "--focus-ms", str(args.focus_ms), "--binary", binary,
                       "--resources", resources, "--scale", str(args.scale),
                       *(["--no-sandbox"] if args.no_sandbox else [])], cwd=root, env=env)
        # Container PID 1 may not reap orphaned Xvfb/IBus/browser children.
        with contextlib.suppress(ChildProcessError):
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if os.waitpid(-1, os.WNOHANG)[0] == 0:
                    time.sleep(.1)
            raise RuntimeError("test descendant still running")
        sys.exit(proc.returncode)


if __name__ == "__main__":
    main()

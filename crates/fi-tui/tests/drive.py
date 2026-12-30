# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Drives `examples/scripted.rs`, given as the argument, in tmux: what `TestBackend` cannot show.
Run it with `just tui`, in a container."""

import os
import pathlib
import signal
import subprocess
import sys
import time

PROGRAM = sys.argv[1]
LIMIT = 30
BEFORE = pathlib.Path("/tmp/stty-before")
AFTER = pathlib.Path("/tmp/stty-after")


def tmux(*args, check=True):
    command = ["tmux", "-u", "-L", "fi", "-f", "/dev/null", *args]
    return subprocess.run(command, check=check, capture_output=True, text=True).stdout


def screen(*args):
    return tmux("capture-pane", "-p", "-t", "x", *args)


def state(name):
    return tmux("display", "-p", "-t", "x", "#{" + name + "}").strip()


def key(*keys):
    tmux("send-keys", "-t", "x", *keys)


def typed(text):
    for character in text:
        key("-l", character)
        time.sleep(0.02)


def send(text):
    typed(text)
    key("Enter")


def wait(what, done):
    end = time.monotonic() + LIMIT
    while not done():
        assert time.monotonic() < end, f"waited for {what}:\n{screen()}"
        time.sleep(0.05)


def shows(text):
    """Waits for `text` on the screen, wherever it is wrapped."""
    squeezed = "".join(text.split())
    wait(repr(text), lambda: squeezed in "".join(screen().split()))


def start(environment=""):
    tmux("kill-server", check=False)
    BEFORE.unlink(missing_ok=True)
    AFTER.unlink(missing_ok=True)
    tmux("new-session", "-d", "-s", "x", "-x", "80", "-y", "24", "sh")
    key("-l", f"PS1='$ '; clear; stty -g > {BEFORE}; echo before fi; "
              f"{environment} {PROGRAM}; code=$?; "
              f"stty -g > {AFTER}; echo exit $code")
    key("Enter")
    wait("the UI", lambda: state("alternate_on") == "1")


def ended(code):
    """Waits for the end with `code`, and checks that the terminal is as before."""
    shows(f"exit {code}")
    assert BEFORE.read_text() == AFTER.read_text(), "stty differs"
    assert state("alternate_on") == "0", "the alternate screen was not left"
    assert state("mouse_any_flag") == "0", "the mouse is still taken"
    assert state("cursor_flag") == "1", "the cursor is hidden"
    assert "before fi" in screen("-S", "-"), "the screen from before is gone"
    # With bracketed paste left on, `cat` would get the marks around the text.
    send("cat -v")
    tmux("set-buffer", "pasted")
    tmux("paste-buffer", "-p", "-t", "x")
    key("Enter")
    key("C-d")
    shows("pasted")
    assert "200~" not in screen(), "bracketed paste is still on"


def typing_and_resizing_while_text_arrives_then_ctrl_d():
    start()
    send("go")
    shows("end1")
    typed("typed while it streams")
    for size in (["-x", "60"], ["-x", "110"], ["-x", "70", "-y", "18"]):
        tmux("resize-window", "-t", "x", *size)
        time.sleep(0.3)
    shows("end40")
    shows("typed while it streams")
    key("C-c")
    key("C-d")
    ended(0)
    words = lambda number: " ".join(["lorem ipsum dolor sit amet"] * (number % 6 + 1))
    want = [f"out {n} {words(n)} 漢字 🦀 end{n}" for n in range(1, 41)]
    # `-J` joins what the terminal wrapped: a line that was printed whole.
    printed = [line.strip() for line in screen("-S", "-", "-J").splitlines()]
    got = [line for line in printed if line.startswith("out ")]
    assert got == want, "the conversation is not there whole, once, in order:\n" + "\n".join(got)


def a_panic():
    start()
    send("caught")
    shows("caught it")
    assert "panicked" not in screen(), "a caught panic was printed over the UI"
    assert state("alternate_on") == "1", "a caught panic gave the terminal back"
    send("panic")
    ended(101)
    assert "panicked" in screen("-S", "-"), "the panic is not said"


def a_kill_while_text_arrives():
    start()
    send("go")
    shows("end1")
    name = pathlib.Path(PROGRAM).name
    found = [p for p in pathlib.Path("/proc").glob("[0-9]*/comm") if p.read_text().strip() == name]
    assert len(found) == 1, found
    os.kill(int(found[0].parent.name), signal.SIGTERM)
    ended(0)


def the_editor_has_the_terminal_to_itself():
    editor = pathlib.Path("/tmp/editor")
    # `read` ends at Enter only on a terminal that fi has given back, and gets all of the line only if fi reads none.
    editor.write_text('#!/bin/sh\necho editor runs\nread -r line\necho "$line" >> "$1"\n')
    editor.chmod(0o755)
    start(f"VISUAL={editor}")
    typed("outside ")
    key("C-g")
    shows("editor runs")
    assert state("alternate_on") == "0", "the editor runs on the screen of the UI"
    send("inside")
    wait("the UI", lambda: state("alternate_on") == "1")
    shows("outside inside")
    # The keys work again.
    key("Enter")
    shows("end1")
    key("C-d")
    ended(0)


def a_command_of_the_user_and_the_menus():
    start()
    send("call")
    shows("$ scripted call")
    send("!echo")
    shows("the output of echo")
    typed("@scr")
    shows("scripted.txt")
    key("Tab")
    shows("@scripted.txt")
    key("C-c")
    typed("/")
    shows("compact the conversation now")
    # Round to the last one, which quits.
    key("Up")
    key("Enter")
    ended(0)


def a_side_question_the_context_and_a_table():
    start()
    send("/btw why")
    shows("Side question")
    shows("beside why")
    key("Escape")
    wait("the end of the side question", lambda: "Side question" not in screen())
    send("/context")
    shows("a compaction now: about 500")
    shows("nu: scripted call")
    key("Escape")
    wait("the end of the context", lambda: "a compaction now" not in screen())
    send("/table")
    shows("Table 1 of 1: scripted table")
    key("s")
    wait("the smaller one first", lambda: screen().find("3 kB") < screen().find("20 kB"))
    key("Escape")
    wait("the end of the table", lambda: "Table 1 of 1" not in screen())
    key("C-d")
    ended(0)


def the_tree_goes_to_a_message_and_another_is_sent():
    start()
    send("/tree")
    shows("Session tree")
    key("Up")
    key("Enter")
    # Before the first message of all, which is back in the prompt.
    shows("went to None")
    shows("first message")
    assert "Session tree" not in screen(), "the tree is still open"
    key("C-c")
    send("short")
    shows("short answer")
    key("C-d")
    ended(0)


def the_review_is_commented_and_sent():
    start()
    send("/review")
    shows("1 file +1 -1")
    # Down, to the added line.
    key("Down")
    key("Down")
    key("Enter")
    shows("enter keep")
    send("name it")
    shows("│ name it")
    key("Escape")
    shows("Review of the changes:")
    shows("scripted.txt:1 > the new line name it")
    assert "esc close" not in screen(), "the review is still open"
    key("Enter")
    shows("got the review")
    key("C-d")
    ended(0)


for scenario in (
    typing_and_resizing_while_text_arrives_then_ctrl_d,
    a_panic,
    a_kill_while_text_arrives,
    the_editor_has_the_terminal_to_itself,
    a_command_of_the_user_and_the_menus,
    the_tree_goes_to_a_message_and_another_is_sent,
    the_review_is_commented_and_sent,
    a_side_question_the_context_and_a_table,
):
    scenario()
    print("ok:", scenario.__name__.replace("_", " "))
tmux("kill-server")

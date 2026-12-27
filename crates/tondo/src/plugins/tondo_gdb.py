"""Tondo's command for gdb, as `tondo dump plugin gdb` writes it.

`tondo [tasks | task <id> | heap | objects | object <address>]` shows the
stopped program as `tondo dump read` shows a dump: the program writes one
when gdb asks it to, with its runtime's `tondo_rt_dump_to`. `tondo locals`
and `tondo print <expression>` show the bindings of the selected frame as
`tondo debug` does, which its runtime's `tondo_rt_debug_to` reads.
"""

import json
import os
import shlex
import subprocess
import tempfile

import gdb

TONDO = "@TONDO@"


def answered(path):
    """The runtime's answer, as `tondo debug` shows it."""
    with open(path) as answer:
        found = json.load(answer)
    if "error" in found:
        return "error: " + found["error"]
    if "locals" in found:
        return "\n".join("%s: %s = %s" % (l["name"], l["type"], l["value"]) for l in found["locals"])
    return "%s = %s" % (found["name"], found["value"])


def place(frame):
    """The address `frame` stands at: in one that waits for a call, whose
    address is where the call returns to, inside the call."""
    newer = frame.newer()
    # An inlined call has no address of its own to return to.
    while newer is not None and newer.type() == gdb.INLINE_FRAME:
        newer = newer.newer()
    waits = newer is not None and newer.type() != gdb.SIGTRAMP_FRAME
    return frame.pc() - 1 if waits else frame.pc()


class Tondo(gdb.Command):
    """Show the stopped Tondo program: tondo [tasks | task <id> | heap | objects | object <address> | locals | print <expression>]."""

    def __init__(self):
        super().__init__("tondo", gdb.COMMAND_DATA)

    def invoke(self, argument, _from_tty):
        inferior = gdb.selected_inferior()
        if inferior.pid == 0:
            raise gdb.GdbError("start a Tondo program first")
        # A new file of this user's alone, as it has the program's values, which is
        # gone once it is read. The program writes it, whoever's that is.
        with tempfile.NamedTemporaryFile(prefix="tondo-gdb-", suffix=".dump.json") as file:
            if os.geteuid() == 0 and os.path.exists("/proc/%d" % inferior.pid):
                os.chown(file.name, os.stat("/proc/%d" % inferior.pid).st_uid, -1)
            self.answer(argument, file.name)

    def answer(self, argument, path):
        # Where the stopped task is: the call's own frames are not its.
        frame = gdb.selected_frame()
        register = "x29" if "aarch64" in frame.architecture().name() else "rbp"
        pc, fp = place(frame), int(frame.read_register(register)) & 0xFFFFFFFFFFFFFFFF
        if argument.split()[:1] in (["locals"], ["print"]):
            asked = argument.strip().replace("\\", "\\\\").replace('"', '\\"')
            call = '((int (*)(const char *, const char *, unsigned long, unsigned long))tondo_rt_debug_to)'
            try:
                written = int(gdb.parse_and_eval(call + '("%s", "%s", %du, %du)' % (path, asked, pc, fp)))
            except gdb.error as error:
                raise gdb.GdbError("the program could not answer: is it a debug build of Tondo? %s" % error)
            if written != 1:
                raise gdb.GdbError("the program could not answer: is it a debug build of Tondo?")
            gdb.write(answered(path) + "\n")
            return
        try:
            call = '((int (*)(const char *, unsigned long, unsigned long))tondo_rt_dump_to)("%s", %du, %du)'
            written = int(gdb.parse_and_eval(call % (path, pc, fp)))
        except gdb.error as error:
            raise gdb.GdbError("the program wrote no dump: is it a Tondo program? %s" % error)
        if written != 1:
            raise gdb.GdbError("the program could not write a dump to %s" % path)
        shown = subprocess.run([TONDO, "dump", "read", path] + shlex.split(argument), capture_output=True, text=True)
        gdb.write((shown.stdout + shown.stderr).rstrip() + "\n")


Tondo()

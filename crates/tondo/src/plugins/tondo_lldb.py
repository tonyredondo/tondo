"""Tondo's command for lldb, as `tondo dump plugin lldb` writes it.

`tondo [tasks | task <id> | heap | objects | object <address>]` shows the
stopped program as `tondo dump read` shows a dump: the program writes one
when lldb asks it to, with its runtime's `tondo_rt_dump_to`. `tondo locals`
and `tondo print <expression>` show the bindings of the selected frame as
`tondo debug` does, which its runtime's `tondo_rt_debug_to` reads.
"""

import json
import os
import shlex
import subprocess
import tempfile

import lldb

TONDO = "@TONDO@"


def tondo(debugger, command, result, _internal):
    process = debugger.GetSelectedTarget().GetProcess()
    if not process.IsValid() or process.GetState() != lldb.eStateStopped:
        result.SetError("stop a Tondo program first")
        return
    # A new file of this user's alone, as it has the program's values, which is gone
    # once it is read. The program writes it, whoever's that is.
    with tempfile.NamedTemporaryFile(prefix="tondo-lldb-", suffix=".dump.json") as file:
        if os.geteuid() == 0 and process.GetProcessInfo().UserIDIsValid():
            os.chown(file.name, process.GetProcessInfo().GetUserID(), -1)
        answer(process, command, result, file.name)


def answer(process, command, result, path):
    frame = process.GetSelectedThread().GetSelectedFrame()
    options = lldb.SBExpressionOptions()
    options.SetTimeoutInMicroSeconds(10 * 1000 * 1000)
    if command.split()[:1] in (["locals"], ["print"]):
        pc, fp = place(frame), frame.FindRegister("fp").GetValueAsUnsigned(0)
        asked = command.strip().replace("\\", "\\\\").replace('"', '\\"')
        call = '(int)tondo_rt_debug_to("%s", "%s", %du, %du)' % (path, asked, pc, fp)
        written = frame.EvaluateExpression(call, options)
        if not written.IsValid() or written.GetValueAsSigned(0) != 1:
            result.SetError("the program could not answer: is it a debug build of Tondo? %s" % written.GetError())
            return
        result.AppendMessage(answered(path))
        return
    # Where the stopped task is: the call's own frames are not its.
    pc, fp = place(frame), frame.FindRegister("fp").GetValueAsUnsigned(0)
    call = '(int)tondo_rt_dump_to("%s", %du, %du)' % (path, pc, fp)
    written = frame.EvaluateExpression(call, options)
    if not written.IsValid() or written.GetValueAsSigned(0) != 1:
        result.SetError("the program wrote no dump: is it a Tondo program? %s" % written.GetError())
        return
    shown = subprocess.run([TONDO, "dump", "read", path] + shlex.split(command), capture_output=True, text=True)
    result.AppendMessage((shown.stdout + shown.stderr).rstrip())


def place(frame):
    """The address `frame` stands at: in one that waits for a call, whose
    address is where the call returns to, inside the call."""
    thread, newer = frame.GetThread(), frame.GetFrameID() - 1
    # An inlined call has no address of its own to return to.
    while newer >= 0 and thread.GetFrameAtIndex(newer).IsInlined():
        newer -= 1
    signals = ("_sigtramp", "__restore_rt", "__kernel_rt_sigreturn")
    waits = newer >= 0 and thread.GetFrameAtIndex(newer).GetFunctionName() not in signals
    return frame.GetPC() - 1 if waits else frame.GetPC()


def answered(path):
    """The runtime's answer, as `tondo debug` shows it."""
    with open(path) as answer:
        found = json.load(answer)
    if "error" in found:
        return "error: " + found["error"]
    if "locals" in found:
        return "\n".join("%s: %s = %s" % (l["name"], l["type"], l["value"]) for l in found["locals"])
    return "%s = %s" % (found["name"], found["value"])


def __lldb_init_module(debugger, _internal):
    debugger.HandleCommand("command script add -o -f %s.tondo tondo" % __name__)

"""`cputime.py <out> <err> <cmd>...` runs a command and prints its user+sys CPU-s, children included.

For Windows: Git Bash's `time` reads about 0 for a native program, so a CPU budget would always pass.
A job object counts every process started inside it. Exits with the command's own code.
"""
import ctypes
import subprocess
import sys
import time
from ctypes import wintypes


class Accounting(ctypes.Structure):
    _fields_ = [
        ("user", ctypes.c_int64),
        ("kernel", ctypes.c_int64),
        ("period_user", ctypes.c_int64),
        ("period_kernel", ctypes.c_int64),
        ("faults", wintypes.DWORD),
        ("processes", wintypes.DWORD),
        ("active", wintypes.DWORD),
        ("terminated", wintypes.DWORD),
    ]


k = ctypes.WinDLL("kernel32", use_last_error=True)
k.CreateJobObjectW.restype = wintypes.HANDLE
k.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
k.GetCurrentProcess.restype = wintypes.HANDLE
k.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
k.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p]

job = k.CreateJobObjectW(None, None)
# This process joins, so a child is inside from its first instruction.
if not job or not k.AssignProcessToJobObject(job, k.GetCurrentProcess()):
    sys.exit(f"cputime: no job object (error {ctypes.get_last_error()})")


def spent():
    a = Accounting()
    if not k.QueryInformationJobObject(job, 1, ctypes.byref(a), ctypes.sizeof(a), None):
        sys.exit(f"cputime: cannot read the job (error {ctypes.get_last_error()})")
    return (a.user + a.kernel) / 1e7 - time.process_time()


before = spent()
with open(sys.argv[1], "wb") as out, open(sys.argv[2], "wb") as err:
    code = subprocess.run(sys.argv[3:], stdout=out, stderr=err).returncode
sys.stdout.write(f"{max(spent() - before, 0):.2f}\n")
sys.stdout.flush()
sys.exit(code)

#!/usr/bin/env python3
"""List only matching app window metadata for scoped demo recording (macOS)."""
import ctypes
import ctypes.util
import json
import plistlib
import sys

cg = ctypes.CDLL(ctypes.util.find_library("CoreGraphics"))
cf = ctypes.CDLL(ctypes.util.find_library("CoreFoundation"))
cg.CGWindowListCopyWindowInfo.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
cg.CGWindowListCopyWindowInfo.restype = ctypes.c_void_p
cf.CFPropertyListCreateData.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_long, ctypes.c_ulong, ctypes.c_void_p]
cf.CFPropertyListCreateData.restype = ctypes.c_void_p
cf.CFDataGetLength.argtypes = [ctypes.c_void_p]
cf.CFDataGetLength.restype = ctypes.c_long
cf.CFDataGetBytePtr.argtypes = [ctypes.c_void_p]
cf.CFDataGetBytePtr.restype = ctypes.c_void_p
cf.CFRelease.argtypes = [ctypes.c_void_p]
windows = cg.CGWindowListCopyWindowInfo(17, 0)
data = cf.CFPropertyListCreateData(None, windows, 100, 0, None)
try:
    entries = plistlib.loads(ctypes.string_at(cf.CFDataGetBytePtr(data), cf.CFDataGetLength(data)))
    query = (sys.argv[1] if len(sys.argv) > 1 else "Shell Projection Demo").lower()
    for entry in entries:
        if query in entry.get("kCGWindowOwnerName", "").lower():
            print(json.dumps(entry, ensure_ascii=False))
finally:
    cf.CFRelease(data)
    cf.CFRelease(windows)

#!/usr/bin/env python3
"""Select a supported device type for an installed iOS runtime. Only prints IDs."""
import json
import sys

def choose(inventory, family):
    if family not in ("iPhone", "iPad"):
        raise ValueError("family must be iPhone or iPad")
    runtimes = [r for r in inventory.get("runtimes", []) if r.get("isAvailable")
                and ".SimRuntime.iOS-" in r.get("identifier", "")
                and int(r["version"].split(".")[0]) >= 17]
    runtimes.sort(key=lambda x: tuple(map(int, x["version"].split("."))), reverse=True)
    for runtime in runtimes:
        types = runtime.get("supportedDeviceTypes") or inventory.get("devicetypes", [])
        major, minor, *rest = map(int, (runtime["version"]+".0.0").split("."))
        osver = (major << 16) | (minor << 8) | rest[0]
        options = [d for d in types if d.get("productFamily", d.get("name","").split(" ")[0]) == family
                   and d.get("name", "").startswith(family)
                   and int(d.get("minRuntimeVersion", 0)) <= osver <= int(d.get("maxRuntimeVersion", 0xFFFFFFFF))]
        if options:
            return options[0]["identifier"], runtime["identifier"]
    raise ValueError(f"no supported {family} device type on an installed iOS 17+ simulator runtime")

if __name__ == "__main__":
    try:
        print(*choose(json.load(sys.stdin), sys.argv[1]), sep="\n")
    except (ValueError, KeyError, IndexError) as e:
        sys.exit(str(e))

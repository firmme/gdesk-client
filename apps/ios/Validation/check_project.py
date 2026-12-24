#!/usr/bin/env python3
"""Lint project membership and the build/test links; does not claim an iOS build."""
import json, pathlib, plistlib, subprocess, sys, xml.etree.ElementTree as ET

def check(ios):
    proj=ios/"GDesk.xcodeproj"
    raw=subprocess.check_output(["plutil","-convert","json","-o","-",str(proj/"project.pbxproj")])
    p=json.loads(raw); o=p["objects"]
    byname={o[k]["name"]:o[k] for k in o[p["rootObject"]]["targets"]}
    for n in ("GDesk","GDeskTests","GDeskUITests"):
        assert n in byname, "missing Xcode target "+n
    t=byname["GDesk"]
    coverage={o[k]["path"] for k in t.get("fileSystemSynchronizedGroups",[])}
    assert "GDesk" in coverage, "production sources must belong to the app target"
    assert not {"GDeskUITests","Validation","Tests"} & coverage, "test harness included in app target"
    conf=o[t["buildConfigurationList"]]["buildConfigurations"]
    for ident in conf:
        s=o[ident]["buildSettings"]
        assert set(str(s["TARGETED_DEVICE_FAMILY"]).split(","))=={"1","2"},"app must target iPhone and iPad"
        assert (ios/s["SWIFT_OBJC_BRIDGING_HEADER"]).is_file(), "missing Rust bridge header"
        assert "gdesk_ios_bridge" in " ".join(s["OTHER_LDFLAGS"]), "target does not link native controller"
        info=plistlib.loads((ios/s["INFOPLIST_FILE"]).read_bytes())
        assert info.get("NSLocalNetworkUsageDescription") and info.get("UIApplicationSupportsIndirectInputEvents")
        assert len(info.get("UISupportedInterfaceOrientations~ipad",[]))==4,"iPad orientation support incomplete"
        for f in ("GDesk/Platform/Transport.swift","GDesk/Media/GDeskMediaPipeline.swift",
                  "GDesk/Interaction/InteractionSurface.swift","GDesk/SessionUI/SessionScreen.swift",
                  "GDeskUITests/ControllerSmokeTests.swift","Tests/Interaction/IMEUIKitTests.swift","Tests/Media/NativeMediaTests.swift"):
            assert (ios/f).is_file(), "missing "+f
    # Explicit hosted XCTest references must be in the target's Sources phase,
    # not just present on disk or in Xcode's project navigator.
    unit=byname["GDeskTests"]
    sources={o[o[f]["fileRef"]]["path"] for phase in unit["buildPhases"]
             if o[phase]["isa"]=="PBXSourcesBuildPhase"
             for f in o[phase]["files"]}
    required={"Tests/Native/PlatformTests.swift","Tests/Interaction/IMEUIKitTests.swift",
              "Tests/Media/NativeMediaTests.swift","Tests/Native/ParityShellTests.swift",
              "Tests/Native/FilesParityTests.swift","Tests/Ports/PortsToolTests.swift",
              "Tests/Terminal/TerminalParityTests.swift"}
    assert required <= sources, "missing hosted XCTest source membership: "+str(required-sources)
    assert all((ios/f).is_file() for f in required)
    scheme=ET.parse(proj/"xcshareddata/xcschemes/GDesk.xcscheme")
    testables=set()
    for e in scheme.findall("./TestAction/Testables/TestableReference"):
        if e.get("skipped")=="YES": continue
        ref=e.find("BuildableReference")
        assert ref is not None and ref.get("BlueprintIdentifier") in o,"invalid scheme target reference"
        n=ref.attrib["BlueprintName"]
        assert o[ref.attrib["BlueprintIdentifier"]]["name"]==n,"scheme names or IDs diverged"
        testables.add(n)
    assert {"GDeskTests","GDeskUITests"}.issubset(testables),"the shared scheme must run both UIKit and UI suites"
    print("PASS project/plist/scheme membership (static only; iOS SDK build/signing not tested here)")

if __name__=="__main__":
    try: check(pathlib.Path(sys.argv[1]) if len(sys.argv)>1 else pathlib.Path(__file__).resolve().parents[1])
    except (AssertionError,KeyError,OSError,ValueError,subprocess.CalledProcessError) as e: sys.exit(str(e))

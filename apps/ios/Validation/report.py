#!/usr/bin/env python3
"""Summarize one sanitized device↔host run, not a benchmark generator."""
import argparse
import json
import math
import sys


def num(row, key):
    n = row.get(key)
    if isinstance(n, bool) or not isinstance(n, (int,float)) or not math.isfinite(n) or n < 0:
        raise ValueError("invalid or absent nonnegative number: "+key)
    return n


def elapsed(row, start, end):
    a, b = num(row,start), num(row,end)
    if b < a:
        raise ValueError("end precedes start: "+end)
    return b-a


def percentile(xs, pct=95):
    return round(sorted(xs)[math.ceil(len(xs)*pct/100)-1], 2) if xs else None


def positive_text(row, key):
    v = row.get(key)
    if not isinstance(v, str) or not v.strip():
        raise ValueError("missing "+key)
    return v


class Evidence:
    def __init__(self):
        self.meta = None
        self.reconnect = []; self.switch = []; self.rotation = []; self.input = []
        self.frames = []; self.last_serial = -1; self.resources = []; self.drops = 0
        self.cases = {}; self.seq = {}; self.failed = set()

    def add(self,r):
        if not isinstance(r,dict):
            raise ValueError("expected event object")
        k=positive_text(r,"kind")
        if self.meta is None and k != "meta":
            raise ValueError("first line must be meta")
        if k == "meta":
            if self.meta is not None:
                raise ValueError("only one device pair per report")
            for field,allowed in (("controller",("iphone","ipad")),("host",("windows","macos")),
                                  ("evidence",("physical","simulator","synthetic")),("path",("direct","relay")),
                                  ("network",("lan","wan"))):
                if r.get(field) not in allowed:
                    raise ValueError("unknown "+field)
            for field in ("build","controller_model","controller_os","host_os"):
                positive_text(r,field)
            if r.get("target_fps")!=60: raise ValueError("soak must request 60 FPS")
            self.meta={key:r[key] for key in ("controller","host","evidence","path","network","build",
                                                 "controller_model","controller_os","host_os","target_fps")}
        elif k in ("reconnect","switch","rotate","input"):
            seq=r.get("trial")
            if not isinstance(seq,int) or isinstance(seq,bool) or seq != self.seq.get(k,0)+1:
                raise ValueError("missing/duplicate trial in "+k)
            self.seq[k]=seq
            if r.get("ok") is not True:
                self.failed.add(k); return
            if k == "reconnect":
                self.reconnect.append(elapsed(r,"tap_ms","first_new_frame_ms"))
                if r.get("stale_frame") is not False or r.get("input_verified") is not True:
                    self.failed.add("stale frame or input not verified after reconnect")
            elif k == "switch":
                self.switch.append(elapsed(r,"tap_ms","first_new_frame_ms"))
                if (positive_text(r,"session_before")!=positive_text(r,"session_after")
                        or positive_text(r,"target")!=positive_text(r,"observed")
                        or positive_text(r,"previous_target")==r["target"] or r.get("input_verified") is not True):
                    self.failed.add("switch did not present and control a new target in the same session")
            elif k == "rotate":
                self.rotation.append(num(r,"max_hit_error_pt"))
                if r.get("fits") is not True or r.get("hits_correct") is not True:
                    self.failed.add("rotation clipping or wrong hit")
            else:
                self.input.append(elapsed(r,"action_ms","visible_feedback_ms"))
        elif k == "frame":
            t=num(r,"present_ms")
            serial=r.get("serial")
            if not isinstance(serial,int) or isinstance(serial,bool) or serial<=self.last_serial:
                raise ValueError("each soak row must represent a newly presented, unique frame")
            self.last_serial=serial
            if self.frames and t <= self.frames[-1]:
                raise ValueError("presentation timestamps not strictly increasing")
            # 1080p permits portrait/landscape, but not silently sampling the 720p case.
            w,h=sorted([num(r,"width_px"),num(r,"height_px")])
            if w<1080 or h<1920: self.failed.add("sub-1080p soak")
            self.frames.append(t)
        elif k == "resource":
            t=num(r,"time_ms")
            if self.resources and t <= self.resources[-1][0]:
                raise ValueError("resource timestamps not strictly increasing")
            self.resources.append((t,num(r,"cpu_pct"),num(r,"rss_mib")))
        elif k == "drop":
            self.drops += 1
        elif k == "check":
            case=positive_text(r,"case")
            if case in self.cases: raise ValueError("duplicate functional check: "+case)
            if not isinstance(r.get("ok"),bool): raise ValueError("check must state ok:true or false")
            self.cases[case] = r["ok"]
            if not r["ok"]: self.failed.add(case)
        else: raise ValueError("unknown event: "+k)

    def result(self):
        if self.meta is None: raise ValueError("missing meta")
        items=[(len(self.reconnect),30,"reconnect"),(len(self.switch),50,"switch"),(len(self.rotation),20,"rotate"),
               (len(self.input),1,"visible input feedback")]
        missing=["%s: %d/%d"%(name,n,need) for n,need,name in items if n<need]
        missing.extend(sorted({"hit_grid","chinese_ime","assist_consent_and_limits","lock_unlock",
             "clipboard_text_image_file","keyboard_no_resize","physical_keyboard","window_restore"}-set(self.cases)))
        deltas=[b-a for a,b in zip(self.frames,self.frames[1:])]
        duration=self.frames[-1]-self.frames[0] if len(self.frames)>1 else 0
        if duration<1_800_000: missing.append("30 min foreground 1080p/60 target soak")
        resource_deltas=[b[0]-a[0] for a,b in zip(self.resources,self.resources[1:])]
        if (not self.frames or not self.resources or self.resources[0][0]>self.frames[0]+60_000
                or self.resources[-1][0]<self.frames[-1]-60_000 or max(resource_deltas,default=0)>60_000):
            missing.append("CPU/RSS samples across soak (<=60s gaps)")
        s95=percentile(self.switch)
        if self.meta["path"]=="direct" and self.meta["network"]=="lan" and s95 is not None and s95>500:
            self.failed.add("direct LAN hot switch P95 > 500 ms")
        if self.drops: self.failed.add("unexpected disconnect during soak")
        warnings=[]
        if deltas and max(deltas)>1000: warnings.append("moving target had a presentation gap > 1 second")
        cpu=[s[1] for s in self.resources]; rss=[s[2] for s in self.resources]
        if self.meta["evidence"]!="physical":
            missing.append("not physical-device evidence")
        return {"run":self.meta,"counts":dict(self.seq),"successful":{"reconnect":len(self.reconnect),
                "switch":len(self.switch),"rotate":len(self.rotation),"input":len(self.input)},
                "milliseconds":{"reconnect_first_frame_p95":percentile(self.reconnect),"switch_first_frame_p95":s95,
                "input_to_visible_p95":percentile(self.input),"frame_interval_p95":percentile(deltas),
                "frame_interval_p99":percentile(deltas,99),"longest_frame_gap":max(deltas,default=None)},
                "soak":{"span_min":round(duration/60000,2),"presentations":len(self.frames),
                "actual_fps":round(1000*len(deltas)/duration,2) if duration else None,
                "unexpected_disconnects":self.drops,"cpu_pct_p95":percentile(cpu),"rss_mib_peak":max(rss,default=None)},
                "pointing_error_pt_max":max(self.rotation,default=None),"failed":sorted(self.failed),
                "missing":missing,"warnings":warnings,"status":"failed" if self.failed else ("incomplete" if missing else "data-complete; review measured performance")}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("jsonl",help="One observed controller/host combination")
    args=parser.parse_args()
    ev=Evidence()
    try:
        with open(args.jsonl,encoding="utf-8") as f:
            for no,line in enumerate(f,1):
                if not line.strip(): continue
                try: ev.add(json.loads(line))
                except (ValueError, KeyError, TypeError) as e: raise ValueError("line %d: %s"%(no,e))
        data=ev.result()
    except (OSError,ValueError) as e:
        sys.exit(str(e))
    print(json.dumps(data,ensure_ascii=False,indent=2))
    sys.exit(2 if data["failed"] else 3 if data["missing"] else 0)

if __name__=="__main__": main()

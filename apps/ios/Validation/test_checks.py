import os
import sys
import unittest
sys.path.insert(0,os.path.dirname(__file__))
from report import Evidence,percentile
from select_sim import choose

META={"kind":"meta","evidence":"synthetic","controller":"iphone","host":"windows","path":"direct","network":"lan",
      "target_fps":60,"build":"fixture-not-a-vcs-id","controller_model":"test","controller_os":"test","host_os":"test"}

class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.ev=Evidence(); self.ev.add(META)
    def test_empty_is_not_success(self):
        out=self.ev.result()
        self.assertEqual(out["status"],"incomplete")
        self.assertEqual(out["milliseconds"]["frame_interval_p95"],None)
        self.assertIn("not physical-device evidence",out["missing"])
    def test_stale_frame_fails_even_if_quick(self):
        self.ev.add(dict(kind="reconnect",trial=1,ok=True,stale_frame=True,input_verified=True,tap_ms=20,first_new_frame_ms=60))
        self.assertEqual(self.ev.result()["status"],"failed")
    def test_switch_must_target_new_window_in_same_connection(self):
        self.ev.add(dict(kind="switch",trial=1,ok=True,target="editor",observed="stale",session_before="1",
                         session_after="2",previous_target="desktop",tap_ms=30,first_new_frame_ms=620,input_verified=False))
        out=self.ev.result()
        self.assertEqual(len(out["failed"]),2); self.assertEqual(out["milliseconds"]["switch_first_frame_p95"],590)
    def test_30_trials_do_not_claim_physical_evidence(self):
        for i in range(30):
            self.ev.add(dict(kind="reconnect",trial=i+1,ok=True,stale_frame=False,input_verified=True,tap_ms=1,first_new_frame_ms=90+i))
        self.assertIn("not physical-device evidence",self.ev.result()["missing"])
    def test_same_clock_and_sequence(self):
        with self.assertRaises(ValueError):self.ev.add(dict(kind="input",trial=1,ok=True,action_ms=99,visible_feedback_ms=2))
        with self.assertRaises(ValueError):self.ev.add(dict(kind="input",trial=4,ok=False))
    def test_duplicate_draws_are_not_frames(self):
        self.ev.add(dict(kind="frame",present_ms=1,serial=1,width_px=1920,height_px=1080))
        with self.assertRaises(ValueError):
            self.ev.add(dict(kind="frame",present_ms=18,serial=1,width_px=1920,height_px=1080))
    def test_percentile_is_nearest_rank(self):
        self.assertEqual(percentile(range(1,51)),48)
    def test_device_does_not_fall_back_to_tv_runtime(self):
        spec={"runtimes":[{"isAvailable":True,"identifier":"com.apple.CoreSimulator.SimRuntime.tvOS-27-0","version":"27.0"},
                          {"isAvailable":True,"identifier":"com.apple.CoreSimulator.SimRuntime.iOS-27-0","version":"27.0",
                           "supportedDeviceTypes":[{"identifier":"example.pad","productFamily":"iPad","name":"iPad Pro"}]}]}
        self.assertEqual(choose(spec,"iPad")[0],"example.pad")
        with self.assertRaises(ValueError):choose(spec,"iPhone")

if __name__=="__main__":unittest.main()

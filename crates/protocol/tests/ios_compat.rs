//! Offline protocol fixtures. This verifies the *real* shared decoder and wire types,
//! not the iOS renderer, logged-in service, network performance or a physical device.
use protocol::{Device, Kind, Msg};
use protocol::app_window::{Offer, Selection, Viewport, WindowArt};
use serde_json::{Value, from_value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../apps/ios/Validation/fixtures/mobile_wire.json")).unwrap()
}

#[test]
fn roster_auth_and_consent_match_the_shared_wire() {
    let f = fixture();
    let all: Vec<Msg> = from_value(f["signalling"].clone()).unwrap();
    assert!(matches!(&all[0], Msg::Challenge(v) if protocol::supports_cross_assist(v)));
    assert!(matches!(&all[1], Msg::Authorize {provider, delete:false} if provider=="github"));
    assert!(matches!(&all[2], Msg::AuthUrl(url) if url.starts_with("https://example.invalid/")));
    assert!(matches!(&all[3], Msg::AuthError(_)));
    assert!(matches!(&all[4], Msg::ConfirmAccount(pin) if pin=="00000000"));
    assert!(matches!(&all[5], Msg::Account {user:Some(1001),..}));
    let Msg::Peers(all_devices) = &all[6] else { panic!("missing roster") };
    let online_hosts: Vec<_> = all_devices.iter().filter(|d: &&Device| d.online && !d.controller_only()).map(|d|d.name.as_str()).collect();
    assert_eq!(online_hosts, ["QA Windows service","QA Mac host"]);
    assert!(matches!(&all[7], Msg::Connect {replace,..} if replace.is_empty()));
    assert!(matches!(&all[8], Msg::Conflict {affected,..} if affected.len()==1));
    assert!(matches!(&all[9], Msg::OpenAssist{machine,..} if machine.len()==12));
    assert!(matches!(&all[10], Msg::Prepare{kind:Kind::Assist,caller:true,confirm_only:true,..}));
    assert!(matches!(&all[11], Msg::Stop(sid) if sid=="test-assist-session"));
    assert!(matches!(&all[12], Msg::Revoked));
}

#[test]
fn identity_and_rows_survive_delayed_wrong_or_missing_previews() {
    let f = fixture();
    let mut offer: Offer = from_value(f["picker"].clone()).unwrap();
    assert!(offer.async_art);
    let big_id = 9_007_199_254_740_993u64;
    assert!(offer.accepts(Selection {id:big_id, pid:101}));
    assert!(!offer.accepts(Selection {id:big_id-1, pid:101}));
    let skeleton = offer.windows.clone();
    let delayed: Vec<WindowArt> = from_value(f["art"].clone()).unwrap();
    offer.merge_art(delayed);
    assert_eq!(skeleton, offer.windows);
    assert_eq!(offer.art.len(),1);
    assert!(offer.art[0].preview_png.is_none() && offer.art[0].icon_png.is_none());
    assert_eq!(offer.art[0].pid, 102);
    assert_eq!(offer.windows[0].title,"示例 – 编辑器");
}

#[test]
fn iphone_ipad_orientation_and_multitasking_metrics_fit_host_limits() {
    let cases:Vec<Viewport> = from_value(fixture()["viewports"].clone()).unwrap();
    for vp in cases {
        assert!(vp.valid(), "{vp:?}");
        let [w,h] = vp.physical().unwrap();
        let [fit_w,fit_h] = vp.fit_window([1920,1080]);
        assert!(fit_w<=1920 && fit_h<=1080 && (fit_w==1920 || fit_h==1080));
        assert!((i64::from(fit_w)*i64::from(h)-i64::from(fit_h)*i64::from(w)).abs()<=i64::from(w.max(h)), "aspect changed");
        let swapped_px = Viewport{width_px:vp.height_px, height_px:vp.width_px, ..vp};
        assert!(!swapped_px.valid(), "stale orientation should be rejected");
    }
}

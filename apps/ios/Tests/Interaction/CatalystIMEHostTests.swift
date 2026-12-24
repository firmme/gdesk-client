#if GDESK_IME_CATALYST_TEST
import UIKit
import Foundation
@main enum NativeQATest {
  @MainActor static func drain() async {
    await withCheckedContinuation { cont in DispatchQueue.main.async { cont.resume() } }
  }
  @MainActor static func main() async {
    let v=GDeskIMEView()
    var words=[String](), backs=0
    v.onText={words.append($0)};v.onBackspace={backs+=1};v.beginDraft()
    v.setMarkedText("ni",selectedRange:NSRange(location:2,length:0))
    v.setMarkedText("nihao",selectedRange:NSRange(location:5,length:0))
    await drain()
    guard words.isEmpty else { print("FAIL preedit \(words)");exit(1) }
    v.setMarkedText("你好",selectedRange:NSRange(location:2,length:0))
    v.unmarkText();await drain()
    guard words==["你好"] else{ print("FAIL committed candidate: \(words)");exit(1) }
    v.insertText("你好");await drain()
    guard words==["你好","你好"] else{ print("FAIL duplicate/lost identical words \(words)");exit(1) }
    v.setMarkedText("zhong",selectedRange:NSRange(location:5,length:0));await drain()
    v.insertText("中");await drain()
    guard words==["你好","你好","中"] else{ print("FAIL marked replacement \(words)");exit(1) }
    v.setMarkedText("abc",selectedRange:NSRange(location:3,length:0));v.deleteBackward();v.clearDraft()
    await drain();v.deleteBackward()
    guard words==["你好","你好","中"] && backs==1 else{ print("FAIL cancelled/empty deletes \(words) \(backs)");exit(1) }
    print("PASS real UIKit offscreen composition: preedit, committed candidate, repeated identical word, marked replacement, cancel and empty backspace.")
  }
}
#endif

#if canImport(UIKit)
import UIKit

// UITextView supplies UIKit's complete UITextInput contract (selection, marked ranges,
// candidate replacement, dictation). AppText is emitted only when UIKit has unmarked
// the text, not from individual physical keystrokes or an editingChanged mirror.
@MainActor class GDeskIMEView:UITextView,UITextViewDelegate {
    var onText: (String)->Void = { _ in }
    var onBackspace: ()->Void = {}
    var onResign: ()->Void = {}
    private var depth = 0, clearing = false, active = false
    private var revision:UInt64 = 0
    init() {
        super.init(frame:.zero,textContainer:nil)
        delegate = self
        isAccessibilityElement = false; accessibilityElementsHidden = true
        isScrollEnabled = false; backgroundColor = .clear; tintColor = .clear; textColor = .clear
        textContainerInset = .zero; textContainer.lineFragmentPadding = 0
        autocorrectionType = .no; autocapitalizationType = .none; spellCheckingType = .no
        smartQuotesType = .no; smartDashesType = .no; smartInsertDeleteType = .no
        inputAssistantItem.leadingBarButtonGroups = []; inputAssistantItem.trailingBarButtonGroups = []
        isUserInteractionEnabled = true
    }
    required init?(coder:NSCoder) { nil }
    override func point(inside point:CGPoint,with event:UIEvent?)->Bool { false }
    override func caretRect(for position:UITextPosition)->CGRect { .zero }
    func beginDraft() { clearDraft(); active = true }
    func clearDraft() {
        revision &+= 1; clearing = true
        if markedTextRange != nil { super.unmarkText() }
        if !(text ?? "").isEmpty { text = "" }
        clearing = false
    }
    private func deliver() {
        guard depth==0, active, !clearing, markedTextRange == nil, !(text ?? "").isEmpty else { return }
        let value = text ?? ""
        clearDraft() // Clear before calling into the transport; reentrant notifications see an empty draft.
        onText(value)
    }
    private func scheduleDelivery() {
        let token = revision
        DispatchQueue.main.async { [weak self] in
            guard let self, token == self.revision else { return }
            self.deliver()
        }
    }
    override func setMarkedText(_ markedText:String?,selectedRange:NSRange) {
        depth+=1; super.setMarkedText(markedText,selectedRange:selectedRange); depth-=1
        // Empty marked text can mean composition was cancelled. The system owns this decision.
        scheduleDelivery()
    }
    override func unmarkText() {
        depth+=1; super.unmarkText(); depth-=1
        // Some keyboards unmark the raw spelling then replace it in the same runloop turn.
        // Give the final replacement precedence. insertText/replace drain explicitly.
        scheduleDelivery()
    }
    override func insertText(_ inserted:String) {
        depth+=1; super.insertText(inserted); depth-=1; deliver()
    }
    override func replace(_ range:UITextRange,withText inserted:String) {
        depth+=1; super.replace(range,withText:inserted); depth-=1; scheduleDelivery()
    }
    override func deleteBackward() {
        if markedTextRange != nil || !(text ?? "").isEmpty {
            depth+=1; super.deleteBackward(); depth-=1; scheduleDelivery()
        } else if active { onBackspace() }
    }
    // Some IMEs do not call insertText when confirming the candidate. Reusing the
    // same drain handles didChange, unmark/selection, or delegated replacements once.
    func textViewDidChange(_ textView:UITextView) { if !clearing { scheduleDelivery() } }
    func textViewDidChangeSelection(_ textView:UITextView) { if !clearing { scheduleDelivery() } }
    override func resignFirstResponder()->Bool {
        active = false; clearDraft()
        let result = super.resignFirstResponder()
        if result { onResign() } else { active = true }
        return result
    }
}
#endif

import Foundation

/// Cells have already been interpreted by the same Rust vt100 parser as Android.
/// Paint at *terminal columns*, not String/UTF-16 offsets: a CJK character owns
/// two cells, combining scalars can belong to one, and blank spans are omitted.
struct TerminalSpan: Equatable {
    let column: Int
    let foreground, background: UInt32
    let style: UInt8
    let text: String
    var cells: Int { style & 4 != 0 ? 2 : text.count }
}

struct TerminalScreenPacket: Equatable {
    let rows, columns, cursorRow, cursorColumn, scrollback: Int
    let flags: UInt8
    let lines: [[TerminalSpan]]
    var cursorVisible: Bool { flags & 1 == 0 && scrollback == 0 }
    var applicationCursor: Bool { flags & 2 != 0 }
    var bracketedPaste: Bool { flags & 4 != 0 }
    static let maxBytes = 4 * 1_024 * 1_024

    init?(_ data: Data) {
        guard (11...Self.maxBytes).contains(data.count) else { return nil }
        var reader = Reader(data: data)
        guard let rows=reader.u16(), (1...200).contains(rows),
              let cols=reader.u16(), (1...400).contains(cols),
              let cr=reader.u16(), let cc=reader.u16(), let flags=reader.u8(),
              let back=reader.u16(), back<=4000 else { return nil }
        var grid=[[TerminalSpan]]()
        grid.reserveCapacity(rows)
        for _ in 0..<rows {
            guard let count=reader.u16(), count<=cols else { return nil }
            var row=[TerminalSpan](), last = -1
            row.reserveCapacity(count)
            for _ in 0..<count {
                guard let col=reader.u16(), col<cols, col>last,
                      let fg=reader.u32(), let bg=reader.u32(), let style=reader.u8(),
                      let len=reader.u16(), len>0, let text=reader.text(len) else { return nil }
                let span=TerminalSpan(column:col, foreground:fg, background:bg, style:style, text:text)
                // The renderer clips at the current grid width even if vt100's
                // rightmost wide cell was truncated by a concurrent resize.
                row.append(span); last=col
            }
            grid.append(row)
        }
        guard reader.at==data.endIndex else { return nil }
        self.rows=rows; columns=cols; cursorRow=min(cr,rows-1); cursorColumn=min(cc,cols-1)
        self.flags=flags; self.scrollback=back; lines=grid
    }

    func text(at row: Int) -> String {
        guard lines.indices.contains(row) else { return "" }
        var result="", end=0
        for span in lines[row] {
            if span.column>end { result.append(String(repeating:" ", count:span.column-end)) }
            result += span.text
            end=max(end,span.column+span.cells)
        }
        while result.last==" " { result.removeLast() }
        return result
    }
    var visibleText: String {
        var end=rows
        while end>0 && lines[end-1].isEmpty { end-=1 }
        return (0..<end).map { text(at:$0) }.joined(separator:"\n")
    }

    private struct Reader {
        let data: Data
        var at: Int
        init(data: Data) { self.data=data; at=data.startIndex }
        mutating func u8()->UInt8? {
            guard at<data.endIndex else { return nil }
            defer { at+=1 }; return data[at]
        }
        mutating func u16()->Int? {
            guard let a=u8(), let b=u8() else { return nil }
            return (Int(a)<<8) | Int(b)
        }
        mutating func u32()->UInt32? {
            guard let a=u16(), let b=u16() else { return nil }
            return (UInt32(a)<<16) | UInt32(b)
        }
        mutating func text(_ n:Int)->String? {
            guard n<=data.endIndex-at else { return nil }
            defer { at+=n }
            return String(bytes:data[at..<at+n], encoding:.utf8)
        }
    }
}

/// PTY keys are bytes, not desktop key events or local echo.
struct TerminalModifiers: OptionSet, Hashable {
    let rawValue:Int
    static let shift=Self(rawValue:1), alt=Self(rawValue:2), control=Self(rawValue:4)
}
enum TerminalKey: String, CaseIterable {
    case up, down, left, right, home, end, pageUp, pageDown, insert, delete
    case tab, escape, backspace, enter
    case f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12
}
enum TerminalInput {
    private static let esc="\u{1b}"
    static func key(_ key: TerminalKey, _ mods: TerminalModifiers=[], applicationCursor:Bool=false)->Data {
        let m=1+mods.rawValue
        let string:String
        switch key {
        case .tab:
            string=(mods.contains(.alt) ? esc : "") + (mods.contains(.shift) ? esc+"[Z" : "\t")
        case .escape,.backspace,.enter:
            let base=(key == .escape ? esc : (key == .backspace ? "\u{7f}" : "\r"))
            string=(mods.contains(.alt) ? esc : "")+base
        case .up,.down,.right,.left,.home,.end,.f1,.f2,.f3,.f4:
            let char:[TerminalKey:String]=[.up:"A",.down:"B",.right:"C",.left:"D",.home:"H",.end:"F",.f1:"P",.f2:"Q",.f3:"R",.f4:"S"]
            let ss3=applicationCursor || [.f1,.f2,.f3,.f4].contains(key)
            string=esc+(m==1 ? (ss3 ? "O" : "[") : "[1;\(m)")+(char[key] ?? "")
        default:
            let code:[TerminalKey:Int]=[.insert:2,.delete:3,.pageUp:5,.pageDown:6,.f5:15,.f6:17,.f7:18,.f8:19,.f9:20,.f10:21,.f11:23,.f12:24]
            string=esc+"[\(code[key] ?? 0)"+(m==1 ? "" : ";\(m)")+"~"
        }
        return Data(string.utf8)
    }

    static func typed(_ text: String, _ mods:TerminalModifiers=[])->Data? {
        guard !text.isEmpty else { return nil }
        var s=normalizedNewlines(text)
        if mods.contains(.shift), s.count==1, let c=s.utf8.first, (97...122).contains(c) { s=s.uppercased() }
        var out=Data()
        if mods.contains(.alt) { out.append(0x1b) }
        if mods.contains(.control) {
            guard s.utf8.count==1, let c=s.utf8.first else { return nil }
            switch c {
            case 0x20,0x40: out.append(0)
            case 0x41...0x5f,0x61...0x7a: out.append(c & 0x1f)
            case 0x3f: out.append(0x7f)
            default: return nil
            }
        } else { out.append(contentsOf:s.utf8) }
        return out
    }
    static func normalizedNewlines(_ text:String)->String {
        text.replacingOccurrences(of:"\r\n",with:"\r").replacingOccurrences(of:"\n",with:"\r")
    }
    /// Paste never auto-reads UIPasteboard. Literal pasted text cannot inject a
    /// bracket terminator or unrelated escape sequence into a bracketed paste.
    static func paste(_ text:String, bracketed:Bool)->Data? {
        guard !text.isEmpty, text.utf8.count<=256*1024 else { return nil }
        let plain=normalizedNewlines(text).unicodeScalars.filter { $0.value == 9 || $0.value == 13 || ($0.value>=32 && !(127...159).contains($0.value)) }
        guard !plain.isEmpty else { return nil }
        let s=String(String.UnicodeScalarView(plain))
        return Data((bracketed ? esc+"[200~"+s+esc+"[201~" : s).utf8)
    }
}

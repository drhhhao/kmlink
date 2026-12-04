import Foundation

/// Windows key wire representation matching `Msg::Key`.
public struct WinKey: Equatable, Hashable, Sendable {
    public let scan: UInt16
    public let ext: Bool
    public let vk: UInt16

    public init(scan: UInt16, ext: Bool, vk: UInt16) {
        self.scan = scan
        self.ext = ext
        self.vk = vk
    }
}

/// Modifier role for macOS CGEventFlags tracking.
public enum MacModifierKind: Equatable, Hashable, Sendable {
    case leftCommand
    case rightCommand
    case leftShift
    case rightShift
    case leftOption
    case rightOption
    case leftControl
    case rightControl
    case capsLock
}

/// Bidirectional keyboard mapping between Windows AT Set-1 scan/VK codes and macOS Carbon/CGKeyCode.
public enum KeyMap {
    // macOS Carbon virtual key codes (HIToolbox Events.h)
    public static let kVK_ANSI_A: UInt16 = 0x00
    public static let kVK_ANSI_S: UInt16 = 0x01
    public static let kVK_ANSI_D: UInt16 = 0x02
    public static let kVK_ANSI_F: UInt16 = 0x03
    public static let kVK_ANSI_H: UInt16 = 0x04
    public static let kVK_ANSI_G: UInt16 = 0x05
    public static let kVK_ANSI_Z: UInt16 = 0x06
    public static let kVK_ANSI_X: UInt16 = 0x07
    public static let kVK_ANSI_C: UInt16 = 0x08
    public static let kVK_ANSI_V: UInt16 = 0x09
    public static let kVK_ANSI_B: UInt16 = 0x0B
    public static let kVK_ANSI_Q: UInt16 = 0x0C
    public static let kVK_ANSI_W: UInt16 = 0x0D
    public static let kVK_ANSI_E: UInt16 = 0x0E
    public static let kVK_ANSI_R: UInt16 = 0x0F
    public static let kVK_ANSI_Y: UInt16 = 0x10
    public static let kVK_ANSI_T: UInt16 = 0x11
    public static let kVK_ANSI_1: UInt16 = 0x12
    public static let kVK_ANSI_2: UInt16 = 0x13
    public static let kVK_ANSI_3: UInt16 = 0x14
    public static let kVK_ANSI_4: UInt16 = 0x15
    public static let kVK_ANSI_6: UInt16 = 0x16
    public static let kVK_ANSI_5: UInt16 = 0x17
    public static let kVK_ANSI_Equal: UInt16 = 0x18
    public static let kVK_ANSI_9: UInt16 = 0x19
    public static let kVK_ANSI_7: UInt16 = 0x1A
    public static let kVK_ANSI_Minus: UInt16 = 0x1B
    public static let kVK_ANSI_8: UInt16 = 0x1C
    public static let kVK_ANSI_0: UInt16 = 0x1D
    public static let kVK_ANSI_RightBracket: UInt16 = 0x1E
    public static let kVK_ANSI_O: UInt16 = 0x1F
    public static let kVK_ANSI_U: UInt16 = 0x20
    public static let kVK_ANSI_LeftBracket: UInt16 = 0x21
    public static let kVK_ANSI_I: UInt16 = 0x22
    public static let kVK_ANSI_P: UInt16 = 0x23
    public static let kVK_Return: UInt16 = 0x24
    public static let kVK_ANSI_L: UInt16 = 0x25
    public static let kVK_ANSI_J: UInt16 = 0x26
    public static let kVK_ANSI_Quote: UInt16 = 0x27
    public static let kVK_ANSI_K: UInt16 = 0x28
    public static let kVK_ANSI_Semicolon: UInt16 = 0x29
    public static let kVK_ANSI_Backslash: UInt16 = 0x2A
    public static let kVK_ANSI_Comma: UInt16 = 0x2B
    public static let kVK_ANSI_Slash: UInt16 = 0x2C
    public static let kVK_ANSI_N: UInt16 = 0x2D
    public static let kVK_ANSI_M: UInt16 = 0x2E
    public static let kVK_ANSI_Period: UInt16 = 0x2F
    public static let kVK_Tab: UInt16 = 0x30
    public static let kVK_Space: UInt16 = 0x31
    public static let kVK_ANSI_Grave: UInt16 = 0x32
    public static let kVK_Delete: UInt16 = 0x33 // Backspace
    public static let kVK_Escape: UInt16 = 0x35
    public static let kVK_RightCommand: UInt16 = 0x36
    public static let kVK_Command: UInt16 = 0x37
    public static let kVK_Shift: UInt16 = 0x38
    public static let kVK_CapsLock: UInt16 = 0x39
    public static let kVK_Option: UInt16 = 0x3A
    public static let kVK_Control: UInt16 = 0x3B
    public static let kVK_RightShift: UInt16 = 0x3C
    public static let kVK_RightOption: UInt16 = 0x3D
    public static let kVK_RightControl: UInt16 = 0x3E
    public static let kVK_ANSI_KeypadDecimal: UInt16 = 0x41
    public static let kVK_ANSI_KeypadMultiply: UInt16 = 0x43
    public static let kVK_ANSI_KeypadPlus: UInt16 = 0x45
    public static let kVK_ANSI_KeypadClear: UInt16 = 0x47
    public static let kVK_ANSI_KeypadDivide: UInt16 = 0x4B
    public static let kVK_ANSI_KeypadEnter: UInt16 = 0x4C
    public static let kVK_ANSI_KeypadMinus: UInt16 = 0x4E
    public static let kVK_ANSI_Keypad0: UInt16 = 0x52
    public static let kVK_ANSI_Keypad1: UInt16 = 0x53
    public static let kVK_ANSI_Keypad2: UInt16 = 0x54
    public static let kVK_ANSI_Keypad3: UInt16 = 0x55
    public static let kVK_ANSI_Keypad4: UInt16 = 0x56
    public static let kVK_ANSI_Keypad5: UInt16 = 0x57
    public static let kVK_ANSI_Keypad6: UInt16 = 0x58
    public static let kVK_ANSI_Keypad7: UInt16 = 0x59
    public static let kVK_ANSI_Keypad8: UInt16 = 0x5B
    public static let kVK_ANSI_Keypad9: UInt16 = 0x5C
    public static let kVK_F5: UInt16 = 0x60
    public static let kVK_F6: UInt16 = 0x61
    public static let kVK_F7: UInt16 = 0x62
    public static let kVK_F3: UInt16 = 0x63
    public static let kVK_F8: UInt16 = 0x64
    public static let kVK_F9: UInt16 = 0x65
    public static let kVK_F11: UInt16 = 0x67
    public static let kVK_F13: UInt16 = 0x69
    public static let kVK_F16: UInt16 = 0x6A
    public static let kVK_F14: UInt16 = 0x6B
    public static let kVK_F10: UInt16 = 0x6D
    public static let kVK_F12: UInt16 = 0x6F
    public static let kVK_F15: UInt16 = 0x71
    public static let kVK_Help: UInt16 = 0x72 // Insert
    public static let kVK_Home: UInt16 = 0x73
    public static let kVK_PageUp: UInt16 = 0x74
    public static let kVK_ForwardDelete: UInt16 = 0x75
    public static let kVK_F4: UInt16 = 0x76
    public static let kVK_End: UInt16 = 0x77
    public static let kVK_F2: UInt16 = 0x78
    public static let kVK_PageDown: UInt16 = 0x79
    public static let kVK_F1: UInt16 = 0x7A
    public static let kVK_LeftArrow: UInt16 = 0x7B
    public static let kVK_RightArrow: UInt16 = 0x7C
    public static let kVK_DownArrow: UInt16 = 0x7D
    public static let kVK_UpArrow: UInt16 = 0x7E

    public static func modifierKind(forMacKeyCode kc: UInt16) -> MacModifierKind? {
        switch kc {
        case kVK_Command: return .leftCommand
        case kVK_RightCommand: return .rightCommand
        case kVK_Shift: return .leftShift
        case kVK_RightShift: return .rightShift
        case kVK_Option: return .leftOption
        case kVK_RightOption: return .rightOption
        case kVK_Control: return .leftControl
        case kVK_RightControl: return .rightControl
        case kVK_CapsLock: return .capsLock
        default: return nil
        }
    }

    /// Maps Windows `(scan, ext, vk)` to macOS `CGKeyCode`.
    public static func winToMac(scan: UInt16, ext: Bool, vk: UInt16, smartModifiers: Bool) -> UInt16? {
        // 1) Handle modifier keys explicitly first (respecting smartModifiers swap).
        if let mod = winModifierToMac(scan: scan, ext: ext, vk: vk, smartModifiers: smartModifiers) {
            return mod
        }

        // 2) Prefer AT Set-1 scan + ext (layout independent).
        if scan != 0, let kc = scanToMac(scan: scan, ext: ext) {
            return kc
        }

        // 3) Fallback to Win32 VK.
        return vkToMac(vk: vk)
    }

    /// Maps macOS `CGKeyCode` to Windows `(scan, ext, vk)`.
    public static func macToWin(macKeyCode kc: UInt16, smartModifiers: Bool) -> WinKey? {
        switch kc {
        // Modifiers
        case kVK_Command:
            return smartModifiers
                ? WinKey(scan: 0x1D, ext: false, vk: 0xA2) // LControl
                : WinKey(scan: 0x5B, ext: true, vk: 0x5B)  // LWin
        case kVK_RightCommand:
            return smartModifiers
                ? WinKey(scan: 0x1D, ext: true, vk: 0xA3)  // RControl
                : WinKey(scan: 0x5C, ext: true, vk: 0x5C)  // RWin
        case kVK_Control:
            return smartModifiers
                ? WinKey(scan: 0x5B, ext: true, vk: 0x5B)  // LWin
                : WinKey(scan: 0x1D, ext: false, vk: 0xA2) // LControl
        case kVK_RightControl:
            return smartModifiers
                ? WinKey(scan: 0x5C, ext: true, vk: 0x5C)  // RWin
                : WinKey(scan: 0x1D, ext: true, vk: 0xA3)  // RControl
        case kVK_Option:
            return WinKey(scan: 0x38, ext: false, vk: 0xA4) // LAlt
        case kVK_RightOption:
            return WinKey(scan: 0x38, ext: true, vk: 0xA5)  // RAlt
        case kVK_Shift:
            return WinKey(scan: 0x2A, ext: false, vk: 0xA0) // LShift
        case kVK_RightShift:
            return WinKey(scan: 0x36, ext: false, vk: 0xA1) // RShift
        case kVK_CapsLock:
            return WinKey(scan: 0x3A, ext: false, vk: 0x14) // CapsLock
        default:
            return macToWinTable[kc]
        }
    }

    private static func winModifierToMac(scan: UInt16, ext: Bool, vk: UInt16, smartModifiers: Bool) -> UInt16? {
        switch vk {
        case 0xA2: // VK_LCONTROL
            return smartModifiers ? kVK_Command : kVK_Control
        case 0x11 where !ext: // generic VK_CONTROL (left)
            return smartModifiers ? kVK_Command : kVK_Control
        case 0xA3: // VK_RCONTROL
            return smartModifiers ? kVK_RightCommand : kVK_RightControl
        case 0x11 where ext: // generic VK_CONTROL (right)
            return smartModifiers ? kVK_RightCommand : kVK_RightControl
        case 0x5B: // VK_LWIN
            return smartModifiers ? kVK_Control : kVK_Command
        case 0x5C: // VK_RWIN
            return smartModifiers ? kVK_RightControl : kVK_RightCommand
        case 0xA4: // VK_LMENU
            return kVK_Option
        case 0x12 where !ext: // generic VK_MENU (left)
            return kVK_Option
        case 0xA5: // VK_RMENU
            return kVK_RightOption
        case 0x12 where ext: // generic VK_MENU (right)
            return kVK_RightOption
        case 0xA0: // VK_LSHIFT
            return kVK_Shift
        case 0x10 where scan != 0x36: // generic VK_SHIFT (left)
            return kVK_Shift
        case 0xA1: // VK_RSHIFT
            return kVK_RightShift
        case 0x10 where scan == 0x36: // generic VK_SHIFT (right)
            return kVK_RightShift
        case 0x14: // VK_CAPITAL
            return kVK_CapsLock
        default:
            break
        }
        // Scan-only modifier check if vk was 0
        if vk == 0 {
            switch (scan, ext) {
            case (0x1D, false): return smartModifiers ? kVK_Command : kVK_Control
            case (0x1D, true): return smartModifiers ? kVK_RightCommand : kVK_RightControl
            case (0x5B, true): return smartModifiers ? kVK_Control : kVK_Command
            case (0x5C, true): return smartModifiers ? kVK_RightControl : kVK_RightCommand
            case (0x38, false): return kVK_Option
            case (0x38, true): return kVK_RightOption
            case (0x2A, false): return kVK_Shift
            case (0x36, false): return kVK_RightShift
            case (0x3A, false): return kVK_CapsLock
            default: break
            }
        }
        return nil
    }

    private static func scanToMac(scan: UInt16, ext: Bool) -> UInt16? {
        if ext {
            switch scan {
            case 0x1C: return kVK_ANSI_KeypadEnter
            case 0x35: return kVK_ANSI_KeypadDivide
            case 0x47: return kVK_Home
            case 0x48: return kVK_UpArrow
            case 0x49: return kVK_PageUp
            case 0x4B: return kVK_LeftArrow
            case 0x4D: return kVK_RightArrow
            case 0x4F: return kVK_End
            case 0x50: return kVK_DownArrow
            case 0x51: return kVK_PageDown
            case 0x52: return kVK_Help // Insert
            case 0x53: return kVK_ForwardDelete
            default: return nil
            }
        }
        switch scan {
        case 0x01: return kVK_Escape
        case 0x02: return kVK_ANSI_1
        case 0x03: return kVK_ANSI_2
        case 0x04: return kVK_ANSI_3
        case 0x05: return kVK_ANSI_4
        case 0x06: return kVK_ANSI_5
        case 0x07: return kVK_ANSI_6
        case 0x08: return kVK_ANSI_7
        case 0x09: return kVK_ANSI_8
        case 0x0A: return kVK_ANSI_9
        case 0x0B: return kVK_ANSI_0
        case 0x0C: return kVK_ANSI_Minus
        case 0x0D: return kVK_ANSI_Equal
        case 0x0E: return kVK_Delete // Backspace
        case 0x0F: return kVK_Tab
        case 0x10: return kVK_ANSI_Q
        case 0x11: return kVK_ANSI_W
        case 0x12: return kVK_ANSI_E
        case 0x13: return kVK_ANSI_R
        case 0x14: return kVK_ANSI_T
        case 0x15: return kVK_ANSI_Y
        case 0x16: return kVK_ANSI_U
        case 0x17: return kVK_ANSI_I
        case 0x18: return kVK_ANSI_O
        case 0x19: return kVK_ANSI_P
        case 0x1A: return kVK_ANSI_LeftBracket
        case 0x1B: return kVK_ANSI_RightBracket
        case 0x1C: return kVK_Return
        case 0x1E: return kVK_ANSI_A
        case 0x1F: return kVK_ANSI_S
        case 0x20: return kVK_ANSI_D
        case 0x21: return kVK_ANSI_F
        case 0x22: return kVK_ANSI_G
        case 0x23: return kVK_ANSI_H
        case 0x24: return kVK_ANSI_J
        case 0x25: return kVK_ANSI_K
        case 0x26: return kVK_ANSI_L
        case 0x27: return kVK_ANSI_Semicolon
        case 0x28: return kVK_ANSI_Quote
        case 0x29: return kVK_ANSI_Grave
        case 0x2B: return kVK_ANSI_Backslash
        case 0x2C: return kVK_ANSI_Z
        case 0x2D: return kVK_ANSI_X
        case 0x2E: return kVK_ANSI_C
        case 0x2F: return kVK_ANSI_V
        case 0x30: return kVK_ANSI_B
        case 0x31: return kVK_ANSI_N
        case 0x32: return kVK_ANSI_M
        case 0x33: return kVK_ANSI_Comma
        case 0x34: return kVK_ANSI_Period
        case 0x35: return kVK_ANSI_Slash
        case 0x37: return kVK_ANSI_KeypadMultiply
        case 0x39: return kVK_Space
        case 0x3B: return kVK_F1
        case 0x3C: return kVK_F2
        case 0x3D: return kVK_F3
        case 0x3E: return kVK_F4
        case 0x3F: return kVK_F5
        case 0x40: return kVK_F6
        case 0x41: return kVK_F7
        case 0x42: return kVK_F8
        case 0x43: return kVK_F9
        case 0x44: return kVK_F10
        case 0x45: return kVK_ANSI_KeypadClear
        case 0x47: return kVK_ANSI_Keypad7
        case 0x48: return kVK_ANSI_Keypad8
        case 0x49: return kVK_ANSI_Keypad9
        case 0x4A: return kVK_ANSI_KeypadMinus
        case 0x4B: return kVK_ANSI_Keypad4
        case 0x4C: return kVK_ANSI_Keypad5
        case 0x4D: return kVK_ANSI_Keypad6
        case 0x4E: return kVK_ANSI_KeypadPlus
        case 0x4F: return kVK_ANSI_Keypad1
        case 0x50: return kVK_ANSI_Keypad2
        case 0x51: return kVK_ANSI_Keypad3
        case 0x52: return kVK_ANSI_Keypad0
        case 0x53: return kVK_ANSI_KeypadDecimal
        case 0x57: return kVK_F11
        case 0x58: return kVK_F12
        case 0x64: return kVK_F13
        case 0x65: return kVK_F14
        case 0x66: return kVK_F15
        case 0x67: return kVK_F16
        default: return nil
        }
    }

    private static func vkToMac(vk: UInt16) -> UInt16? {
        switch vk {
        case 0x08: return kVK_Delete
        case 0x09: return kVK_Tab
        case 0x0D: return kVK_Return
        case 0x1B: return kVK_Escape
        case 0x20: return kVK_Space
        case 0x21: return kVK_PageUp
        case 0x22: return kVK_PageDown
        case 0x23: return kVK_End
        case 0x24: return kVK_Home
        case 0x25: return kVK_LeftArrow
        case 0x26: return kVK_UpArrow
        case 0x27: return kVK_RightArrow
        case 0x28: return kVK_DownArrow
        case 0x2D: return kVK_Help
        case 0x2E: return kVK_ForwardDelete
        case 0x30: return kVK_ANSI_0
        case 0x31: return kVK_ANSI_1
        case 0x32: return kVK_ANSI_2
        case 0x33: return kVK_ANSI_3
        case 0x34: return kVK_ANSI_4
        case 0x35: return kVK_ANSI_5
        case 0x36: return kVK_ANSI_6
        case 0x37: return kVK_ANSI_7
        case 0x38: return kVK_ANSI_8
        case 0x39: return kVK_ANSI_9
        case 0x41: return kVK_ANSI_A
        case 0x42: return kVK_ANSI_B
        case 0x43: return kVK_ANSI_C
        case 0x44: return kVK_ANSI_D
        case 0x45: return kVK_ANSI_E
        case 0x46: return kVK_ANSI_F
        case 0x47: return kVK_ANSI_G
        case 0x48: return kVK_ANSI_H
        case 0x49: return kVK_ANSI_I
        case 0x4A: return kVK_ANSI_J
        case 0x4B: return kVK_ANSI_K
        case 0x4C: return kVK_ANSI_L
        case 0x4D: return kVK_ANSI_M
        case 0x4E: return kVK_ANSI_N
        case 0x4F: return kVK_ANSI_O
        case 0x50: return kVK_ANSI_P
        case 0x51: return kVK_ANSI_Q
        case 0x52: return kVK_ANSI_R
        case 0x53: return kVK_ANSI_S
        case 0x54: return kVK_ANSI_T
        case 0x55: return kVK_ANSI_U
        case 0x56: return kVK_ANSI_V
        case 0x57: return kVK_ANSI_W
        case 0x58: return kVK_ANSI_X
        case 0x59: return kVK_ANSI_Y
        case 0x5A: return kVK_ANSI_Z
        case 0x60: return kVK_ANSI_Keypad0
        case 0x61: return kVK_ANSI_Keypad1
        case 0x62: return kVK_ANSI_Keypad2
        case 0x63: return kVK_ANSI_Keypad3
        case 0x64: return kVK_ANSI_Keypad4
        case 0x65: return kVK_ANSI_Keypad5
        case 0x66: return kVK_ANSI_Keypad6
        case 0x67: return kVK_ANSI_Keypad7
        case 0x68: return kVK_ANSI_Keypad8
        case 0x69: return kVK_ANSI_Keypad9
        case 0x6A: return kVK_ANSI_KeypadMultiply
        case 0x6B: return kVK_ANSI_KeypadPlus
        case 0x6D: return kVK_ANSI_KeypadMinus
        case 0x6E: return kVK_ANSI_KeypadDecimal
        case 0x6F: return kVK_ANSI_KeypadDivide
        case 0x70: return kVK_F1
        case 0x71: return kVK_F2
        case 0x72: return kVK_F3
        case 0x73: return kVK_F4
        case 0x74: return kVK_F5
        case 0x75: return kVK_F6
        case 0x76: return kVK_F7
        case 0x77: return kVK_F8
        case 0x78: return kVK_F9
        case 0x79: return kVK_F10
        case 0x7A: return kVK_F11
        case 0x7B: return kVK_F12
        case 0x7C: return kVK_F13
        case 0x7D: return kVK_F14
        case 0x7E: return kVK_F15
        case 0x7F: return kVK_F16
        case 0xBA: return kVK_ANSI_Semicolon
        case 0xBB: return kVK_ANSI_Equal
        case 0xBC: return kVK_ANSI_Comma
        case 0xBD: return kVK_ANSI_Minus
        case 0xBE: return kVK_ANSI_Period
        case 0xBF: return kVK_ANSI_Slash
        case 0xC0: return kVK_ANSI_Grave
        case 0xDB: return kVK_ANSI_LeftBracket
        case 0xDC: return kVK_ANSI_Backslash
        case 0xDD: return kVK_ANSI_RightBracket
        case 0xDE: return kVK_ANSI_Quote
        default: return nil
        }
    }

    private static let macToWinTable: [UInt16: WinKey] = [
        kVK_Escape: WinKey(scan: 0x01, ext: false, vk: 0x1B),
        kVK_ANSI_1: WinKey(scan: 0x02, ext: false, vk: 0x31),
        kVK_ANSI_2: WinKey(scan: 0x03, ext: false, vk: 0x32),
        kVK_ANSI_3: WinKey(scan: 0x04, ext: false, vk: 0x33),
        kVK_ANSI_4: WinKey(scan: 0x05, ext: false, vk: 0x34),
        kVK_ANSI_5: WinKey(scan: 0x06, ext: false, vk: 0x35),
        kVK_ANSI_6: WinKey(scan: 0x07, ext: false, vk: 0x36),
        kVK_ANSI_7: WinKey(scan: 0x08, ext: false, vk: 0x37),
        kVK_ANSI_8: WinKey(scan: 0x09, ext: false, vk: 0x38),
        kVK_ANSI_9: WinKey(scan: 0x0A, ext: false, vk: 0x39),
        kVK_ANSI_0: WinKey(scan: 0x0B, ext: false, vk: 0x30),
        kVK_ANSI_Minus: WinKey(scan: 0x0C, ext: false, vk: 0xBD),
        kVK_ANSI_Equal: WinKey(scan: 0x0D, ext: false, vk: 0xBB),
        kVK_Delete: WinKey(scan: 0x0E, ext: false, vk: 0x08),
        kVK_Tab: WinKey(scan: 0x0F, ext: false, vk: 0x09),
        kVK_ANSI_Q: WinKey(scan: 0x10, ext: false, vk: 0x51),
        kVK_ANSI_W: WinKey(scan: 0x11, ext: false, vk: 0x57),
        kVK_ANSI_E: WinKey(scan: 0x12, ext: false, vk: 0x45),
        kVK_ANSI_R: WinKey(scan: 0x13, ext: false, vk: 0x52),
        kVK_ANSI_T: WinKey(scan: 0x14, ext: false, vk: 0x54),
        kVK_ANSI_Y: WinKey(scan: 0x15, ext: false, vk: 0x59),
        kVK_ANSI_U: WinKey(scan: 0x16, ext: false, vk: 0x55),
        kVK_ANSI_I: WinKey(scan: 0x17, ext: false, vk: 0x49),
        kVK_ANSI_O: WinKey(scan: 0x18, ext: false, vk: 0x4F),
        kVK_ANSI_P: WinKey(scan: 0x19, ext: false, vk: 0x50),
        kVK_ANSI_LeftBracket: WinKey(scan: 0x1A, ext: false, vk: 0xDB),
        kVK_ANSI_RightBracket: WinKey(scan: 0x1B, ext: false, vk: 0xDD),
        kVK_Return: WinKey(scan: 0x1C, ext: false, vk: 0x0D),
        kVK_ANSI_A: WinKey(scan: 0x1E, ext: false, vk: 0x41),
        kVK_ANSI_S: WinKey(scan: 0x1F, ext: false, vk: 0x53),
        kVK_ANSI_D: WinKey(scan: 0x20, ext: false, vk: 0x44),
        kVK_ANSI_F: WinKey(scan: 0x21, ext: false, vk: 0x46),
        kVK_ANSI_G: WinKey(scan: 0x22, ext: false, vk: 0x47),
        kVK_ANSI_H: WinKey(scan: 0x23, ext: false, vk: 0x48),
        kVK_ANSI_J: WinKey(scan: 0x24, ext: false, vk: 0x4A),
        kVK_ANSI_K: WinKey(scan: 0x25, ext: false, vk: 0x4B),
        kVK_ANSI_L: WinKey(scan: 0x26, ext: false, vk: 0x4C),
        kVK_ANSI_Semicolon: WinKey(scan: 0x27, ext: false, vk: 0xBA),
        kVK_ANSI_Quote: WinKey(scan: 0x28, ext: false, vk: 0xDE),
        kVK_ANSI_Grave: WinKey(scan: 0x29, ext: false, vk: 0xC0),
        kVK_ANSI_Backslash: WinKey(scan: 0x2B, ext: false, vk: 0xDC),
        kVK_ANSI_Z: WinKey(scan: 0x2C, ext: false, vk: 0x5A),
        kVK_ANSI_X: WinKey(scan: 0x2D, ext: false, vk: 0x58),
        kVK_ANSI_C: WinKey(scan: 0x2E, ext: false, vk: 0x43),
        kVK_ANSI_V: WinKey(scan: 0x2F, ext: false, vk: 0x56),
        kVK_ANSI_B: WinKey(scan: 0x30, ext: false, vk: 0x42),
        kVK_ANSI_N: WinKey(scan: 0x31, ext: false, vk: 0x4E),
        kVK_ANSI_M: WinKey(scan: 0x32, ext: false, vk: 0x4D),
        kVK_ANSI_Comma: WinKey(scan: 0x33, ext: false, vk: 0xBC),
        kVK_ANSI_Period: WinKey(scan: 0x34, ext: false, vk: 0xBE),
        kVK_ANSI_Slash: WinKey(scan: 0x35, ext: false, vk: 0xBF),
        kVK_ANSI_KeypadMultiply: WinKey(scan: 0x37, ext: false, vk: 0x6A),
        kVK_Space: WinKey(scan: 0x39, ext: false, vk: 0x20),
        kVK_F1: WinKey(scan: 0x3B, ext: false, vk: 0x70),
        kVK_F2: WinKey(scan: 0x3C, ext: false, vk: 0x71),
        kVK_F3: WinKey(scan: 0x3D, ext: false, vk: 0x72),
        kVK_F4: WinKey(scan: 0x3E, ext: false, vk: 0x73),
        kVK_F5: WinKey(scan: 0x3F, ext: false, vk: 0x74),
        kVK_F6: WinKey(scan: 0x40, ext: false, vk: 0x75),
        kVK_F7: WinKey(scan: 0x41, ext: false, vk: 0x76),
        kVK_F8: WinKey(scan: 0x42, ext: false, vk: 0x77),
        kVK_F9: WinKey(scan: 0x43, ext: false, vk: 0x78),
        kVK_F10: WinKey(scan: 0x44, ext: false, vk: 0x79),
        kVK_F11: WinKey(scan: 0x57, ext: false, vk: 0x7A),
        kVK_F12: WinKey(scan: 0x58, ext: false, vk: 0x7B),
        kVK_F13: WinKey(scan: 0x64, ext: false, vk: 0x7C),
        kVK_F14: WinKey(scan: 0x65, ext: false, vk: 0x7D),
        kVK_F15: WinKey(scan: 0x66, ext: false, vk: 0x7E),
        kVK_F16: WinKey(scan: 0x67, ext: false, vk: 0x7F),
        kVK_ANSI_KeypadClear: WinKey(scan: 0x00, ext: true, vk: 0x90),
        kVK_ANSI_Keypad7: WinKey(scan: 0x47, ext: false, vk: 0x67),
        kVK_ANSI_Keypad8: WinKey(scan: 0x48, ext: false, vk: 0x68),
        kVK_ANSI_Keypad9: WinKey(scan: 0x49, ext: false, vk: 0x69),
        kVK_ANSI_KeypadMinus: WinKey(scan: 0x4A, ext: false, vk: 0x6D),
        kVK_ANSI_Keypad4: WinKey(scan: 0x4B, ext: false, vk: 0x64),
        kVK_ANSI_Keypad5: WinKey(scan: 0x4C, ext: false, vk: 0x65),
        kVK_ANSI_Keypad6: WinKey(scan: 0x4D, ext: false, vk: 0x66),
        kVK_ANSI_KeypadPlus: WinKey(scan: 0x4E, ext: false, vk: 0x6B),
        kVK_ANSI_Keypad1: WinKey(scan: 0x4F, ext: false, vk: 0x61),
        kVK_ANSI_Keypad2: WinKey(scan: 0x50, ext: false, vk: 0x62),
        kVK_ANSI_Keypad3: WinKey(scan: 0x51, ext: false, vk: 0x63),
        kVK_ANSI_Keypad0: WinKey(scan: 0x52, ext: false, vk: 0x60),
        kVK_ANSI_KeypadDecimal: WinKey(scan: 0x53, ext: false, vk: 0x6E),
        kVK_ANSI_KeypadEnter: WinKey(scan: 0x1C, ext: true, vk: 0x0D),
        kVK_ANSI_KeypadDivide: WinKey(scan: 0x35, ext: true, vk: 0x6F),
        kVK_Home: WinKey(scan: 0x47, ext: true, vk: 0x24),
        kVK_UpArrow: WinKey(scan: 0x48, ext: true, vk: 0x26),
        kVK_PageUp: WinKey(scan: 0x49, ext: true, vk: 0x21),
        kVK_LeftArrow: WinKey(scan: 0x4B, ext: true, vk: 0x25),
        kVK_RightArrow: WinKey(scan: 0x4D, ext: true, vk: 0x27),
        kVK_End: WinKey(scan: 0x4F, ext: true, vk: 0x23),
        kVK_DownArrow: WinKey(scan: 0x50, ext: true, vk: 0x28),
        kVK_PageDown: WinKey(scan: 0x51, ext: true, vk: 0x22),
        kVK_Help: WinKey(scan: 0x52, ext: true, vk: 0x2D),
        kVK_ForwardDelete: WinKey(scan: 0x53, ext: true, vk: 0x2E),
    ]

    public static func hotkeyDisplayName(_ code: UInt16) -> String {
        switch code {
        case kVK_F1: return "F1"
        case kVK_F2: return "F2"
        case kVK_F3: return "F3"
        case kVK_F4: return "F4"
        case kVK_F5: return "F5"
        case kVK_F6: return "F6"
        case kVK_F7: return "F7"
        case kVK_F8: return "F8"
        case kVK_F9: return "F9"
        case kVK_F10: return "F10"
        case kVK_F11: return "F11"
        case kVK_F12: return "F12"
        case kVK_F13: return "F13"
        case kVK_F14: return "F14"
        case kVK_F15: return "F15"
        default: return String(format: "0x%02X", code)
        }
    }

    public static let selectableHotkeys: [UInt16] = [
        kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10, kVK_F11, kVK_F12, kVK_F13, kVK_F14
    ]
}

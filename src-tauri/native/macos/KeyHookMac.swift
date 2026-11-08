import AppKit
import ApplicationServices
import Carbon
import CoreGraphics
import CoreMedia
import Foundation

// Keyboard telemetry (`telemetry/keys.jsonl`, specified in
// docs/keyboard-telemetry.md): a listen-only event tap for key-down, key-up and
// modifier changes, beside the mouse tap. The tap resolves what only the OS
// knows at the key's time (the physical key, held modifiers, the layout's label
// for a possible shortcut, the text caret, the focused window) and hands it to
// Rust as `NativeKeyInput` lines; Rust applies the shared rules
// (`telemetry::keys`) and writes the file.
//
// Typed characters are never looked up: a label is resolved only while
// Control, Option or Command is held, and only shortcuts are ever written
// with one.

// JSON sink installed by Rust. Called only from the key persistence worker.
// Nonzero means persistence failed.
typealias KeyTelemetrySink = @convention(c) (UnsafePointer<CChar>?) -> Int32
private let keysSinkLock = NSLock()
private var keysSink: KeyTelemetrySink?
@_cdecl("aeroshoot_macos_register_keys_sink")
func registerKeysSink(_ sink: KeyTelemetrySink?) {
  keysSinkLock.lock(); keysSink = sink; keysSinkLock.unlock()
}

/// The `held` bits of the Rust contract (`telemetry::keys::Held`).
enum KeyHeld {
  static let ctrlLeft: UInt8 = 1
  static let ctrlRight: UInt8 = 2
  static let altLeft: UInt8 = 4
  static let altRight: UInt8 = 8
  static let shiftLeft: UInt8 = 16
  static let shiftRight: UInt8 = 32
  static let metaLeft: UInt8 = 64
  static let metaRight: UInt8 = 128
  /// Control, Option or Command: a key pressed with one may be a shortcut.
  static let command: UInt8 = ctrlLeft | ctrlRight | altLeft | altRight | metaLeft | metaRight

  /// Device-dependent modifier bits of `CGEventFlags` (IOLLEvent.h, `NX_DEVICE*KEYMASK`).
  private static let deviceBits: [(UInt64, UInt8)] = [
    (0x0000_0001, ctrlLeft), (0x0000_2000, ctrlRight),
    (0x0000_0020, altLeft), (0x0000_0040, altRight),
    (0x0000_0002, shiftLeft), (0x0000_0004, shiftRight),
    (0x0000_0008, metaLeft), (0x0000_0010, metaRight),
  ]

  static func from(_ flags: CGEventFlags) -> UInt8 {
    var held: UInt8 = 0
    for (mask, bit) in deviceBits where flags.rawValue & mask != 0 { held |= bit }
    // Synthetic events may carry only the side-less flags: count them as left.
    if flags.contains(.maskControl) && held & (ctrlLeft | ctrlRight) == 0 { held |= ctrlLeft }
    if flags.contains(.maskAlternate) && held & (altLeft | altRight) == 0 { held |= altLeft }
    if flags.contains(.maskShift) && held & (shiftLeft | shiftRight) == 0 { held |= shiftLeft }
    if flags.contains(.maskCommand) && held & (metaLeft | metaRight) == 0 { held |= metaLeft }
    return held
  }

  /// The bit of a modifier key, by virtual key code.
  static func bit(forKeyCode keyCode: Int64) -> UInt8? {
    switch keyCode {
    case 0x3B: return ctrlLeft
    case 0x3E: return ctrlRight
    case 0x3A: return altLeft
    case 0x3D: return altRight
    case 0x38: return shiftLeft
    case 0x3C: return shiftRight
    case 0x37: return metaLeft
    case 0x36: return metaRight
    default: return nil
    }
  }
}

/// macOS virtual key codes (Events.h `kVK_*`) to W3C `KeyboardEvent.code`.
/// Keys not listed (Caps Lock, fn, media and input-method keys) are ignored.
let macKeyCodes: [Int64: String] = [
  0x00: "KeyA", 0x01: "KeyS", 0x02: "KeyD", 0x03: "KeyF", 0x04: "KeyH", 0x05: "KeyG",
  0x06: "KeyZ", 0x07: "KeyX", 0x08: "KeyC", 0x09: "KeyV", 0x0A: "IntlBackslash", 0x0B: "KeyB",
  0x0C: "KeyQ", 0x0D: "KeyW", 0x0E: "KeyE", 0x0F: "KeyR", 0x10: "KeyY", 0x11: "KeyT",
  0x12: "Digit1", 0x13: "Digit2", 0x14: "Digit3", 0x15: "Digit4", 0x16: "Digit6", 0x17: "Digit5",
  0x18: "Equal", 0x19: "Digit9", 0x1A: "Digit7", 0x1B: "Minus", 0x1C: "Digit8", 0x1D: "Digit0",
  0x1E: "BracketRight", 0x1F: "KeyO", 0x20: "KeyU", 0x21: "BracketLeft", 0x22: "KeyI", 0x23: "KeyP",
  0x24: "Enter", 0x25: "KeyL", 0x26: "KeyJ", 0x27: "Quote", 0x28: "KeyK", 0x29: "Semicolon",
  0x2A: "Backslash", 0x2B: "Comma", 0x2C: "Slash", 0x2D: "KeyN", 0x2E: "KeyM", 0x2F: "Period",
  0x30: "Tab", 0x31: "Space", 0x32: "Backquote", 0x33: "Backspace", 0x35: "Escape",
  0x36: "MetaRight", 0x37: "MetaLeft", 0x38: "ShiftLeft", 0x3A: "AltLeft", 0x3B: "ControlLeft",
  0x3C: "ShiftRight", 0x3D: "AltRight", 0x3E: "ControlRight",
  0x40: "F17", 0x41: "NumpadDecimal", 0x43: "NumpadMultiply", 0x45: "NumpadAdd",
  0x4B: "NumpadDivide", 0x4C: "NumpadEnter", 0x4E: "NumpadSubtract", 0x4F: "F18", 0x50: "F19",
  0x51: "NumpadEqual", 0x52: "Numpad0", 0x53: "Numpad1", 0x54: "Numpad2", 0x55: "Numpad3",
  0x56: "Numpad4", 0x57: "Numpad5", 0x58: "Numpad6", 0x59: "Numpad7", 0x5A: "F20",
  0x5B: "Numpad8", 0x5C: "Numpad9", 0x5D: "IntlYen", 0x5E: "IntlRo", 0x5F: "NumpadComma",
  0x60: "F5", 0x61: "F6", 0x62: "F7", 0x63: "F3", 0x64: "F8", 0x65: "F9", 0x67: "F11",
  0x69: "F13", 0x6A: "F16", 0x6B: "F14", 0x6D: "F10", 0x6E: "ContextMenu", 0x6F: "F12",
  0x71: "F15", 0x72: "Insert", 0x73: "Home", 0x74: "PageUp", 0x75: "Delete", 0x76: "F4",
  0x77: "End", 0x78: "F2", 0x79: "PageDown", 0x7A: "F1", 0x7B: "ArrowLeft", 0x7C: "ArrowRight",
  0x7D: "ArrowDown", 0x7E: "ArrowUp",
]

final class KeyHookMac {
  private let lock = NSLock()
  private let worker = DispatchQueue(label: "ai.aeroshoot.keys.persistence", qos: .utility)
  private let exited = DispatchGroup()
  private var timer: DispatchSourceTimer?
  private var tap: CFMachPort?
  private var loop: CFRunLoop?
  private var stopping = false
  private var records: [[String: Any]] = []
  private var lost: (start: UInt64, end: UInt64, count: UInt64)?
  /// Key events handed to the worker and not yet resolved.
  private var pending = 0
  private let capacity = 1024
  private var failure: String?
  /// Keys are not delivered: the tap timed out, was disabled, or permission went away.
  private var hookLost = false
  private var tapTimedOut = false
  private var hookGone = false
  private var secureSince: UInt64?
  private var layout: Data?
  private var layoutObserver: NSObjectProtocol?
  private var focusCache: (time: UInt64, inside: Bool?)?
  private let sourceID: String
  private let epochUs: Int64
  private let offsetUs: UInt64
  /// The mouse stream's current geometry, for carets; nil without one.
  private let geometry: () -> (id: String, bounds: CGRect)?
#if KEY_CONTRACT_TESTS
  var listenAccessOverride: Bool?
#endif

  init(sourceID: String, epoch: CMTime, offsetUs: UInt64,
       geometry: @escaping () -> (id: String, bounds: CGRect)?) {
    self.sourceID = sourceID
    self.geometry = geometry
    epochUs = CMTimeConvertScale(epoch, timescale: 1_000_000, method: .roundTowardZero).value
    self.offsetUs = offsetUs
  }

  // CGEvent timestamps are host uptime nanoseconds, on the media recorder's
  // CoreMedia host epoch, exactly as in MouseHookMac.
  func sessionTime(_ nanoseconds: UInt64) -> UInt64 {
    let delta = Int64(clamping: nanoseconds / 1000) - epochUs
    return UInt64(max(0, Int64(clamping: offsetUs) + delta))
  }
  private func now() -> UInt64 {
    let host = CMClockGetTime(CMClockGetHostTimeClock())
    let us = CMTimeConvertScale(host, timescale: 1_000_000, method: .roundTowardZero).value
    return UInt64(max(0, Int64(clamping: offsetUs) + us - epochUs))
  }

  private func hasListenAccess() -> Bool {
#if KEY_CONTRACT_TESTS
    if let override = listenAccessOverride { return override }
#endif
    return listenEventAccessGranted()
  }

  // Called with lock held.
  private func enqueue(_ record: [String: Any], at time: UInt64) {
    if records.count >= capacity - 1 {
      countLost(at: time)
      return
    }
    if let lost {
      records.append(["record": "gap", "reason": "queue_overflow", "start_us": lost.start,
        "end_us": max(lost.end, lost.start), "dropped_events": lost.count])
      self.lost = nil
    }
    records.append(record)
  }

  // Called with lock held.
  private func countLost(at time: UInt64) {
    if let previous = lost { lost = (previous.start, max(previous.end, time), previous.count + 1) }
    else { lost = (time, time, 1) }
  }

  // Called with lock held. Keys stop arriving from `time` until restored.
  private func markHookLost(at time: UInt64) {
    guard !hookLost else { return }
    hookLost = true
    enqueue(["record": "hook_lost", "t_us": time], at: time)
  }

  func start() {
    DispatchQueue.main.async { [weak self] in self?.refreshLayout() }
    layoutObserver = DistributedNotificationCenter.default().addObserver(
      forName: NSNotification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String),
      object: nil, queue: .main) { [weak self] _ in self?.refreshLayout() }
    guard hasListenAccess() else {
      // Input Monitoring is missing: no keys for the whole recording.
      lock.lock(); hookGone = true; markHookLost(at: now()); lock.unlock()
      worker.async { [weak self] in self?.drain() }
      return
    }
    let timer = DispatchSource.makeTimerSource(queue: worker)
    timer.schedule(deadline: .now(), repeating: .milliseconds(100))
    timer.setEventHandler { [weak self] in self?.poll() }
    self.timer = timer; timer.resume()
    exited.enter()
    Thread.detachNewThread { [self] in
      defer { exited.leave() }
      let types: [CGEventType] = [.keyDown, .keyUp, .flagsChanged]
      let mask = types.reduce(CGEventMask(0)) { $0 | (CGEventMask(1) << $1.rawValue) }
      let port = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap,
        options: .listenOnly, eventsOfInterest: mask, callback: { _, type, event, context in
          if let context {
            Unmanaged<KeyHookMac>.fromOpaque(context).takeUnretainedValue().receive(type, event)
          }
          return Unmanaged.passUnretained(event)
        }, userInfo: Unmanaged.passUnretained(self).toOpaque())
      guard let port, let source = CFMachPortCreateRunLoopSource(nil, port, 0) else {
        lock.lock(); hookGone = true; markHookLost(at: now()); lock.unlock()
        return
      }
      let current = CFRunLoopGetCurrent()!
      CFRunLoopAddSource(current, source, .commonModes)
      lock.lock(); tap = port; loop = current; let stopNow = stopping; lock.unlock()
      if !stopNow {
        while true {
          lock.lock(); let done = stopping; lock.unlock()
          if done { break }
          CFRunLoopRunInMode(.defaultMode, 0.1, false)
        }
      }
      CGEvent.tapEnable(tap: port, enable: false)
      CFMachPortInvalidate(port)
      CFRunLoopRemoveSource(current, source, .commonModes)
      lock.lock(); tap = nil; loop = nil; lock.unlock()
    }
  }

  /// On the tap thread: copy what the event says and hand it to the worker.
  private func receive(_ type: CGEventType, _ event: CGEvent) {
    lock.lock(); defer { lock.unlock() }
    guard !stopping, failure == nil else { return }
    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
      markHookLost(at: now())
      // A timeout is re-enabled by the worker; a user disable is final.
      if type == .tapDisabledByTimeout { tapTimedOut = true } else { hookGone = true }
      return
    }
    guard type == .keyDown || type == .keyUp || type == .flagsChanged else { return }
    // Auto-repeat: a held key counts once.
    if type == .keyDown && event.getIntegerValueField(.keyboardEventAutorepeat) != 0 { return }
    let time = sessionTime(event.timestamp)
    let keyCode = event.getIntegerValueField(.keyboardEventKeycode)
    var held = KeyHeld.from(event.flags)
    var down = type == .keyDown
    var modifier = false
    if type == .flagsChanged {
      if let bit = KeyHeld.bit(forKeyCode: keyCode) {
        // The flags already include this key's new state.
        down = held & bit != 0
        held &= ~bit
        modifier = true
      } else {
        down = true   // Caps Lock or fn: ignored, but it breaks a lone Cmd tap.
      }
    }
    guard pending < capacity else { countLost(at: time); return }
    pending += 1
    let key = KeyObservation(time: time, keyCode: keyCode, down: down, held: held, modifier: modifier)
    worker.async { [weak self] in self?.record(key) }
  }

  struct KeyObservation {
    let time: UInt64
    let keyCode: Int64
    let down: Bool
    let held: UInt8
    let modifier: Bool
  }

  /// On the worker: resolve label, caret and focus, then queue the key.
  func record(_ key: KeyObservation) {
    var record: [String: Any] = ["record": "key", "t_us": key.time, "down": key.down,
      "held": Int(key.held), "code": macKeyCodes[key.keyCode] ?? NSNull()]
    let possibleShortcut = key.held & KeyHeld.command != 0
    if key.down && !key.modifier {
      if possibleShortcut {
        if let label = label(forKeyCode: key.keyCode) { record["label"] = label }
      } else if let caret = caret() {
        record["caret"] = caret
      }
      if let focus = focusInsideSource(at: key.time) { record["focus_inside_source"] = focus }
    } else if !key.down && key.modifier && (key.keyCode == 0x37 || key.keyCode == 0x36) {
      // A lone Cmd tap is written at its release.
      if let focus = focusInsideSource(at: key.time) { record["focus_inside_source"] = focus }
    }
    lock.lock()
    pending -= 1
    enqueue(record, at: key.time)
    lock.unlock()
  }

  /// Every 100 ms on the worker: tap health, secure input, then a tick that
  /// ends idle typing runs and flushes the file.
  private func poll() {
    let time = now()
    lock.lock()
    if tapTimedOut && !hookGone {
      tapTimedOut = false
      if hasListenAccess(), let tap {
        CGEvent.tapEnable(tap: tap, enable: true)
        hookLost = false
        enqueue(["record": "hook_restored", "t_us": time], at: time)
      } else {
        // Input Monitoring was revoked: no keys from here to the end.
        hookGone = true
      }
    }
    // While secure event input is on (password fields), keys never reach the tap.
    let secure = IsSecureEventInputEnabled()
    if secure && secureSince == nil {
      secureSince = time
    } else if !secure, let start = secureSince {
      secureSince = nil
      enqueue(["record": "gap", "reason": "secure_input", "start_us": start, "end_us": time,
        "dropped_events": 0], at: time)
    }
    enqueue(["record": "tick", "t_us": time], at: time)
    lock.unlock()
    drain()
  }

  private func drain() {
    lock.lock()
    var batch = records; records.removeAll(keepingCapacity: true)
    if let lost {
      batch.append(["record": "gap", "reason": "queue_overflow", "start_us": lost.start,
        "end_us": max(lost.end, lost.start), "dropped_events": lost.count])
      self.lost = nil
    }
    let failed = failure != nil
    lock.unlock()
    guard !failed, !batch.isEmpty else { return }
    keysSinkLock.lock(); let sink = keysSink; keysSinkLock.unlock()
    for record in batch {
      guard let sink, let data = try? JSONSerialization.data(withJSONObject: record),
        let json = String(data: data, encoding: .utf8), json.withCString({ sink($0) }) == 0 else {
        lock.lock(); failure = "Keyboard telemetry persistence failed"; lock.unlock(); return
      }
    }
  }

  func setPaused(_ value: Bool) {
    lock.lock(); defer { lock.unlock() }
    guard !stopping else { return }
    let time = now()
    enqueue(["record": "paused", "t_us": time, "paused": value], at: time)
  }

  func stop() -> String? {
    lock.lock(); stopping = true; let runLoop = loop; lock.unlock()
    if let runLoop { CFRunLoopStop(runLoop) }
    exited.wait()
    if let timer {
      timer.setEventHandler {}
      timer.cancel()
    }
    timer = nil
    if let layoutObserver { DistributedNotificationCenter.default().removeObserver(layoutObserver) }
    layoutObserver = nil
    // Keys already handed to the worker run before this block.
    worker.sync {
      lock.lock()
      let time = now()
      if let start = secureSince {
        secureSince = nil
        enqueue(["record": "gap", "reason": "secure_input", "start_us": start, "end_us": time,
          "dropped_events": 0], at: time)
      }
      enqueue(["record": "finish", "t_us": time], at: time)
      lock.unlock()
      drain()
    }
    lock.lock(); defer { lock.unlock() }
    return failure
  }

  // MARK: Label, caret and focus

  /// Caches the active layout. Text Input Sources are read on the main thread.
  private func refreshLayout() {
    var data: Data?
    if let source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
       let property = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) {
      data = Unmanaged<CFData>.fromOpaque(property).takeUnretainedValue() as Data
    }
    lock.lock(); layout = data; lock.unlock()
  }

  /// The key's character in the active layout with no modifiers.
  func label(forKeyCode keyCode: Int64) -> String? {
    lock.lock(); let layout = self.layout; lock.unlock()
    guard let layout else { return nil }
    return layout.withUnsafeBytes { raw -> String? in
      guard let pointer = raw.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self) else { return nil }
      var deadKeyState: UInt32 = 0
      var length = 0
      var chars = [UniChar](repeating: 0, count: 4)
      let status = UCKeyTranslate(pointer, UInt16(keyCode), UInt16(kUCKeyActionDisplay), 0,
        UInt32(LMGetKbdType()), OptionBits(1 << kUCKeyTranslateNoDeadKeysBit), &deadKeyState,
        chars.count, &length, &chars)
      guard status == noErr, length > 0 else { return nil }
      return String(utf16CodeUnits: chars, count: length)
    }
  }

  /// The focused element's caret through Accessibility, when this app is
  /// trusted; normalized like a mouse event under the mouse geometry.
  private func caret() -> [String: Any]? {
    guard AXIsProcessTrusted(), let geometry = geometry() else { return nil }
    let system = AXUIElementCreateSystemWide()
    // A hung app must not stall the key queue.
    AXUIElementSetMessagingTimeout(system, 0.1)
    var focused: CFTypeRef?
    guard AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute as CFString, &focused) == .success,
      let focused, CFGetTypeID(focused) == AXUIElementGetTypeID() else { return nil }
    let element = focused as! AXUIElement
    var range: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, kAXSelectedTextRangeAttribute as CFString, &range) == .success,
      let range else { return nil }
    var bounds: CFTypeRef?
    guard AXUIElementCopyParameterizedAttributeValue(element,
        kAXBoundsForRangeParameterizedAttribute as CFString, range, &bounds) == .success,
      let bounds, CFGetTypeID(bounds) == AXValueGetTypeID() else { return nil }
    var rect = CGRect.zero
    guard AXValueGetValue(bounds as! AXValue, .cgRect, &rect), rect != .zero else { return nil }
    // Accessibility uses the same top-left global points as the mouse geometry.
    return KeyHookMac.normalizedCaret(id: geometry.id, bounds: geometry.bounds,
      x: rect.minX, y: rect.midY)
  }

  static func normalizedCaret(id: String, bounds: CGRect, x: CGFloat, y: CGFloat) -> [String: Any]? {
    guard bounds.width > 0, bounds.height > 0 else { return nil }
    let normX = Double((x - bounds.minX) / bounds.width)
    let normY = Double((y - bounds.minY) / bounds.height)
    guard normX >= 0, normX < 1, normY >= 0, normY < 1 else { return nil }
    let round = { (value: Double) in (value * 10_000).rounded() / 10_000 }
    return ["geometry_id": id, "norm_x": round(normX), "norm_y": round(normY)]
  }

  /// Whether the frontmost app's front window is in the recorded source.
  /// Cached briefly: the window list is not free and focus changes slowly.
  private func focusInsideSource(at time: UInt64) -> Bool? {
    if let cache = focusCache, time >= cache.time, time - cache.time < 250_000 { return cache.inside }
    let inside = frontWindowInsideSource()
    focusCache = (time, inside)
    return inside
  }

  private func frontWindowInsideSource() -> Bool? {
    guard let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier,
      let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
        kCGNullWindowID) as? [[String: Any]] else { return nil }
    // The list is front to back: the app's first normal-layer window has focus.
    guard let front = windows.first(where: { window in
      (window[kCGWindowOwnerPID as String] as? Int).map { pid_t($0) } == pid
        && (window[kCGWindowLayer as String] as? Int) == 0
    }) else { return nil }
    if sourceID.hasPrefix("window:"), let id = Int(sourceID.dropFirst(7)) {
      return (front[kCGWindowNumber as String] as? Int) == id
    }
    if sourceID.hasPrefix("display:"), let id = UInt32(sourceID.dropFirst(8)),
       let dictionary = front[kCGWindowBounds as String] as? [String: Any],
       let rect = CGRect(dictionaryRepresentation: dictionary as CFDictionary) {
      return CGDisplayBounds(id).contains(CGPoint(x: rect.midX, y: rect.midY))
    }
    return nil
  }
}

#if KEY_CONTRACT_TESTS
private let capturedKeysLock = NSLock()
private var capturedKeys: [String] = []
private func capturingKeysSink(_ ptr: UnsafePointer<CChar>?) -> Int32 {
  guard let ptr else { return -1 }
  capturedKeysLock.lock(); capturedKeys.append(String(cString: ptr)); capturedKeysLock.unlock()
  return 0
}

extension KeyHookMac {
  static func runContractTests() {
    testHeldBitsFromFlags()
    testKeyCodesAreW3CCodes()
    testCaretNormalization()
    testDeniedPermissionLosesTheHookUntilStop()
    testTypingKeysCarryNoLabel()
    print("Key telemetry contracts passed (no event tap installed)")
  }

  private static func makeHook() -> KeyHookMac {
    KeyHookMac(sourceID: "display:0", epoch: CMTime(value: 1, timescale: 1), offsetUs: 100,
      geometry: { nil })
  }

  private static func testHeldBitsFromFlags() {
    let flags = CGEventFlags(rawValue: CGEventFlags.maskCommand.rawValue | 0x10
      | CGEventFlags.maskShift.rawValue | 0x02)
    assert(KeyHeld.from(flags) == KeyHeld.metaRight | KeyHeld.shiftLeft)
    // Side-less synthetic flags count as left.
    assert(KeyHeld.from(.maskAlternate) == KeyHeld.altLeft)
    assert(KeyHeld.from([]) == 0)
    assert(KeyHeld.bit(forKeyCode: 0x37) == KeyHeld.metaLeft)
    assert(KeyHeld.bit(forKeyCode: 0x39) == nil)   // Caps Lock is not a modifier here
  }

  private static func testKeyCodesAreW3CCodes() {
    assert(macKeyCodes[0x23] == "KeyP" && macKeyCodes[0x2C] == "Slash")
    assert(macKeyCodes[0x24] == "Enter" && macKeyCodes[0x4C] == "NumpadEnter")
    assert(macKeyCodes[0x60] == "F5" && macKeyCodes[0x7E] == "ArrowUp")
    assert(Set(macKeyCodes.values).count == macKeyCodes.count)
  }

  private static func testCaretNormalization() {
    let bounds = CGRect(x: -1920, y: 0, width: 1920, height: 1080)
    let caret = normalizedCaret(id: "mouse-g1", bounds: bounds, x: -960, y: 540)
    assert(caret?["norm_x"] as? Double == 0.5 && caret?["geometry_id"] as? String == "mouse-g1")
    assert(normalizedCaret(id: "mouse-g1", bounds: bounds, x: 10, y: 540) == nil)
  }

  private static func testDeniedPermissionLosesTheHookUntilStop() {
    capturedKeysLock.lock(); capturedKeys.removeAll(); capturedKeysLock.unlock()
    registerKeysSink(capturingKeysSink)
    let hook = makeHook()
    hook.listenAccessOverride = false
    hook.start()
    assert(hook.tap == nil)
    assert(hook.stop() == nil)
    capturedKeysLock.lock(); let lines = capturedKeys; capturedKeysLock.unlock()
    assert(lines.first?.contains("\"hook_lost\"") == true)
    assert(lines.last?.contains("\"finish\"") == true)
    registerKeysSink(nil)
  }

  private static func testTypingKeysCarryNoLabel() {
    capturedKeysLock.lock(); capturedKeys.removeAll(); capturedKeysLock.unlock()
    registerKeysSink(capturingKeysSink)
    let hook = makeHook()
    hook.layout = nil
    hook.record(KeyObservation(time: 1_000, keyCode: 0x00, down: true, held: KeyHeld.shiftLeft, modifier: false))
    hook.record(KeyObservation(time: 2_000, keyCode: 0x00, down: true, held: KeyHeld.metaLeft, modifier: false))
    hook.drain()
    capturedKeysLock.lock(); let lines = capturedKeys; capturedKeysLock.unlock()
    assert(lines.count == 2)
    assert(!lines[0].contains("label"))
    assert(lines[0].contains("\"code\":\"KeyA\"") && lines[0].contains("\"held\":16"))
    registerKeysSink(nil)
  }
}
#endif

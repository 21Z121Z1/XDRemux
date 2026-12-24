import Darwin
import Foundation

private func writeRawStderr(_ message: String) {
    let bytes = Array(message.utf8)
    bytes.withUnsafeBytes { raw in
        guard let base = raw.baseAddress else { return }
        var offset = 0
        while offset < raw.count {
            let written = write(STDERR_FILENO, base.advanced(by: offset), raw.count - offset)
            if written <= 0 { break }
            offset += written
        }
    }
}

/// Async-signal-safe crash stack writer for native framework crashes (SIGSEGV etc.)
/// that bypass Swift error handling. Uses `backtrace_symbols_fd` (no malloc) and
/// re-raises the original signal with its default disposition so callers still
/// observe termination by signal (e.g. signal 11).
private func liveVideoCrashHandler(_ signalNumber: Int32) {
    writeRawStderr("\n[apple-adapter fatal signal] native backtrace:\n")
    var frames = [UnsafeMutableRawPointer?](repeating: nil, count: 128)
    let count = backtrace(&frames, Int32(frames.count))
    backtrace_symbols_fd(&frames, count, STDERR_FILENO)
    signal(signalNumber, SIG_DFL)
    raise(signalNumber)
}

func installLiveVideoCrashDiagnostics() {
    _ = liveVideoSignalHandlersInstalled
}

private let liveVideoSignalHandlersInstalled: Void = {
    for sig in [SIGSEGV, SIGBUS, SIGILL, SIGTRAP, SIGABRT] {
        signal(sig, liveVideoCrashHandler)
    }
}()

/// Stage breadcrumbs for `XDREMUX_TRACE_LIVE_STYLES=1` runs. Writes straight to
/// STDERR via unbuffered POSIX `write` so messages survive a subsequent native crash.
func liveVideoTrace(_ stage: String) {
    guard ProcessInfo.processInfo.environment["XDREMUX_TRACE_LIVE_STYLES"] == "1" else { return }
    writeRawStderr("[live-video] \(stage)\n")
}

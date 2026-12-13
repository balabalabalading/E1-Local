import Foundation

// The recorder can sleep while the Mac remains awake. An authenticated list
// or a completed WeType session proves the recorder is back even if the
// independent KEYS channel failed repeatedly while it slept.
struct KeyRecovery {
    private(set) var due = Date.distantPast
    private var failures = 0
    private var retriedAfterPreparation = false

    mutating func attempt(at now: Date) {
        due = now.addingTimeInterval(min(30, Double(1 << failures)))
        failures = min(failures + 1, 5)
    }

    mutating func observe(previous: Snapshot?, next: Snapshot, now: Date) {
        if next.keys.listening == true {
            self = Self()
        } else if !next.keys.active {
            if next.keys.blockedByCapture == true {
                // An OEM capture owns the stop button. Retrying never stops it.
                due = min(due, now.addingTimeInterval(5))
            } else if previous?.keys.listening == true {
                self = Self()
                due = now.addingTimeInterval(0.35)
            } else if (previous?.microphone.owner == .consumer && previous?.microphone.active == true
                        && !next.microphone.active && !next.microphone.error)
                        || (next.connection?.state == "connected" && next.connection?.recordings != nil) {
                self = Self()
            } else if !retriedAfterPreparation && previous?.microphone.prepared == false
                       && next.microphone.prepared && !next.microphone.active {
                // Warming establishes a fresh authenticated connection but is
                // itself retried. Spend this shortcut only once per outage.
                retriedAfterPreparation = true
                due = .distantPast
            }
        }
    }
}

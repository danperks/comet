import Foundation

/// What the model picker offers for a chat and what a pick there does,
/// worked out from the chat's state. Pure, so `CoreSessionSource` and the
/// tests feed it the same way.
///
/// Between turns a pick applies at once. While a turn runs (or a send is on
/// its way to start one), a host that parks picks (`nextTurnConfig`) still
/// offers every provider: the pick waits on the chat row and the host starts
/// the next turn on it, the running turn untouched. Picking the chat's own
/// provider and model again withdraws a parked pick. An older host keeps the
/// old rule: only the current provider until the turn ends.
struct ModelPickerPlan: Equatable {
    /// A provider and model, as the chat row and the picker name them.
    struct Pick: Equatable {
        var harness: String
        var model: String?
    }

    enum Effect: Equatable {
        /// Nothing is running: a pick applies now.
        case now
        /// A turn is running: a pick is parked for the next turn.
        case nextTurn
        /// A turn is running and the host can't park a pick: the current
        /// provider's models only.
        case lockedToProvider
        /// The host never switches provider.
        case noProviderSwitch
    }

    /// What happens to a pick.
    enum Outcome: Equatable {
        /// Write it as the chat's config.
        case apply(Pick)
        /// Park it for the next turn.
        case park(Pick)
        /// The chat's own provider and model again: nothing stays parked.
        case withdraw
    }

    let effect: Effect
    /// Provider tabs, the chat's current provider first.
    let providers: [String]
    /// What the picker ticks: the parked pick when there is one, else the
    /// chat's own.
    let ticked: Pick
    /// Shown under the ticked provider's list.
    let note: String?

    static func make(
        current: Pick,
        currentLabel: String,
        pending: Pick?,
        pendingLabel: String?,
        offered: [String],
        hostSwitchesProviders: Bool,
        hostParksPicks: Bool,
        turnRunning: Bool,
        sendPending: Bool
    ) -> ModelPickerPlan {
        let busy = turnRunning || sendPending
        let effect: Effect = !hostSwitchesProviders ? .noProviderSwitch
            : !busy ? .now
            : hostParksPicks ? .nextTurn
            : .lockedToProvider
        let others = effect == .now || effect == .nextTurn
            ? offered.filter { $0 != current.harness }
            : []
        let ticked = pending ?? current
        let note: String? = switch effect {
        case .now, .nextTurn:
            pending != nil && pendingLabel != nil ? Self.pendingNote(pendingLabel!)
                : effect == .nextTurn ? "Picks apply on your next message; this turn keeps running on \(currentLabel)."
                : nil
        case .lockedToProvider: "You can switch provider when this turn ends."
        case .noProviderSwitch: "This computer needs a newer Zeron to switch provider."
        }
        return ModelPickerPlan(effect: effect, providers: [current.harness] + others, ticked: ticked, note: note)
    }

    /// The footer over another provider's list.
    func footer(for label: String) -> String {
        "Your next message continues this chat with \(label)."
    }

    /// What picking `pick` does, against the chat's own `current` config.
    func outcome(of pick: Pick, current: Pick) -> Outcome {
        switch effect {
        case .now, .lockedToProvider, .noProviderSwitch: .apply(pick)
        case .nextTurn: pick == current ? .withdraw : .park(pick)
        }
    }

    /// "Cursor · Claude Fable 5.1", for the parked pick.
    static func pendingLabel(providerLabel: String, modelLabel: String) -> String {
        "\(providerLabel) · \(modelLabel)"
    }

    /// Under the parked pick's list, and on the composer's model chip.
    static func pendingNote(_ label: String) -> String {
        "Switches to \(label) on your next message."
    }

    /// The composer's model chip while a pick is parked.
    static func pendingChipTitle(modelLabel: String) -> String {
        "Next: \(modelLabel)"
    }
}

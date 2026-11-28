// Lock Screen + Control Center buttons. The kinds are the controls' persisted
// identity: renaming one drops the controls people have placed.

import AppIntents
import SwiftUI
import WidgetKit

struct OpenHomeControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: "dev.cometnative.Zeron.controls.home") {
            ControlWidgetButton(action: OpenZeronHomeIntent()) {
                // A control template renders symbol images only — a plain
                // imageset draws as the "?" placeholder — so the mark ships as
                // a custom SF Symbol.
                Label("Zeron", image: "ZeronSymbol")
            }
        }
        .displayName("Zeron")
        .description("Open Zeron.")
    }
}

struct OpenLiveSessionControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: "dev.cometnative.Zeron.controls.live") {
            ControlWidgetButton(action: OpenLiveSessionIntent()) {
                Label("Live session", systemImage: "sparkles")
            }
        }
        .displayName("Live session")
        .description("Jump to a session that is working or waiting for you.")
    }
}

struct StartNewChatControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: "dev.cometnative.Zeron.controls.new") {
            ControlWidgetButton(action: StartNewChatIntent()) {
                Label("New chat", systemImage: "plus.message")
            }
        }
        .displayName("New chat")
        .description("Start a new Zeron chat.")
    }
}

import SwiftUI
import WidgetKit

/// Our widgets, mounted in the extension's `ZeronLiveActivityBundle`.
struct ZeronWidgetBundle: WidgetBundle {
    var body: some Widget {
        SessionActivityWidget()
        SessionsWidget()
        OpenHomeControl()
        OpenLiveSessionControl()
        StartNewChatControl()
    }
}

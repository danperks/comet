import SwiftUI
import WidgetKit

@main
struct ZeronLiveActivityBundle: WidgetBundle {
    var body: some Widget {
        VoiceLiveActivity()
        ZeronWidgetBundle().body
    }
}

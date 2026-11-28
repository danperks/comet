import UIKit

/// A new chat that keeps the open session's machine, project, and model.
@MainActor
enum SiblingChat {
    static func present(from controller: UIViewController, chatId: String, app: AppModel) {
        let draft = draft(matching: app.row(chatId), fallback: app.lastDraft)
        var current: UIViewController? = controller
        while let c = current {
            if let split = c as? SplitRootController {
                split.presentSeededSession(prompt: nil, seed: draft, isolated: true)
                return
            }
            if let tabs = c as? MainTabController {
                tabs.presentSeededSession(prompt: nil, seed: draft, isolated: true)
                return
            }
            current = c.parent
        }
        if let split = controller.view.window?.rootViewController as? SplitRootController {
            split.presentSeededSession(prompt: nil, seed: draft, isolated: true)
        } else if let tabs = controller.view.window?.rootViewController as? MainTabController {
            tabs.presentSeededSession(prompt: nil, seed: draft, isolated: true)
        }
    }

    /// Project when the chat has one; otherwise the host itself. The model
    /// stays on the harness that chat is using.
    static func draft(matching row: SessionRow?, fallback: NewSessionDraft) -> NewSessionDraft {
        var draft = NewSessionDraft()
        draft.projectId = row?.project?.id
        draft.hostId = row?.project == nil ? row?.deviceId : nil
        draft.harness = row?.harness ?? fallback.harness
        draft.model = row?.model
        draft.effort = row?.reasoning
        draft.branch = row?.branch
        draft.cloud = row?.isCloud == true ? true : nil
        return draft
    }
}

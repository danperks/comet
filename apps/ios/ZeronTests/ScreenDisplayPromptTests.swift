import XCTest
@testable import Zeron

final class ScreenDisplayPromptTests: XCTestCase {
    // MARK: What is offered

    func testTheChoicesAreMirrorThenFittedThenNewThenAppMode() {
        XCTAssertEqual(ScreenDisplayChoice.allCases, [.mirror, .mirrorFitted, .newDisplay, .appMode])
        XCTAssertEqual(ScreenDisplayChoice.mirrorFitted.rawValue, "mirrorFitted")
        XCTAssertEqual(ScreenDisplayChoice.appMode.rawValue, "appMode")
        XCTAssertEqual(
            ScreenDisplayOffer(ScreenDisplayChoice.allCases).choices,
            [.mirror, .mirrorFitted, .newDisplay, .appMode]
        )
    }

    func testOnlyThePassedChoicesAreOfferedInTheSameOrderHoweverPassed() {
        // A host that can't fit its desktop to the phone.
        XCTAssertEqual(ScreenDisplayOffer([.mirror, .newDisplay]).choices, [.mirror, .newDisplay])
        XCTAssertEqual(ScreenDisplayOffer([.newDisplay, .mirror]).choices, [.mirror, .newDisplay])
        XCTAssertEqual(
            ScreenDisplayOffer([.newDisplay, .mirrorFitted, .mirror]).choices,
            [.mirror, .mirrorFitted, .newDisplay]
        )
        XCTAssertEqual(ScreenDisplayOffer([.newDisplay, .mirrorFitted]).choices, [.mirrorFitted, .newDisplay])
        XCTAssertEqual(ScreenDisplayOffer([.mirrorFitted]).choices, [.mirrorFitted])
        // Each once.
        XCTAssertEqual(ScreenDisplayOffer([.newDisplay, .mirror, .newDisplay]).choices, [.mirror, .newDisplay])
        XCTAssertEqual(ScreenDisplayOffer([]).choices, [])
    }

    func testTheFirstCardIsHighlightedUntilAnotherIsTapped() {
        let all = ScreenDisplayOffer(ScreenDisplayChoice.allCases)
        XCTAssertEqual(all.selection(picked: nil), .mirror)
        XCTAssertEqual(all.selection(picked: .newDisplay), .newDisplay)

        let withoutMirror = ScreenDisplayOffer([.newDisplay, .mirrorFitted])
        XCTAssertEqual(withoutMirror.selection(picked: nil), .mirrorFitted)
        // A tapped card the host no longer offers is not what Continue sends.
        XCTAssertEqual(ScreenDisplayOffer([.mirror, .newDisplay]).selection(picked: .mirrorFitted), .mirror)

        XCTAssertNil(ScreenDisplayOffer([]).selection(picked: nil))
        XCTAssertNil(ScreenDisplayOffer([]).selection(picked: .mirror))
    }

    // MARK: Layout

    /// The widths a prompt gets on an iPhone Duo: its outer screen's safe
    /// area and whole width, its inner screen (and the half-folded pane,
    /// which is as wide), and both turned sideways.
    private let duoWidths: [CGFloat] = [382, 466, 669, 678, 951]

    func testThreeCardsFitSideBySideOnEveryDuoScreen() {
        for width in duoWidths {
            let layout = ScreenDisplayPromptLayout(width: width, cards: 3)
            XCTAssertFalse(layout.scrolls, "\(width)")
            XCTAssertGreaterThanOrEqual(layout.cardWidth, ScreenDisplayPromptLayout.minimumCard, "\(width)")
            XCTAssertLessThanOrEqual(layout.cardWidth, ScreenDisplayPromptLayout.maximumCard, "\(width)")
            XCTAssertLessThanOrEqual(
                layout.panelWidth, width - 2 * ScreenDisplayPromptLayout.margin + 0.001,
                "\(width): the panel keeps off the edges"
            )
            let row = 3 * layout.cardWidth + 2 * ScreenDisplayPromptLayout.spacing
            XCTAssertLessThanOrEqual(
                row, layout.panelWidth - 2 * ScreenDisplayPromptLayout.padding + 0.001,
                "\(width): the cards are inside the panel"
            )
        }
        // The outer screen is the tight one.
        XCTAssertEqual(ScreenDisplayPromptLayout(width: 382, cards: 3).cardWidth, (338 - 12) / 3, accuracy: 0.001)
        // With room to spare the panel stops growing.
        XCTAssertEqual(ScreenDisplayPromptLayout(width: 951, cards: 3).panelWidth, 564)
        XCTAssertEqual(ScreenDisplayPromptLayout(width: 951, cards: 3).cardWidth, 176)
    }

    func testCardsTooNarrowToReadScrollSidewaysInstead() {
        // A narrow phone.
        let narrow = ScreenDisplayPromptLayout(width: 320, cards: 3)
        XCTAssertTrue(narrow.scrolls)
        XCTAssertGreaterThanOrEqual(narrow.cardWidth, ScreenDisplayPromptLayout.minimumCard)
        let row = narrow.panelWidth - 2 * ScreenDisplayPromptLayout.padding
        XCTAssertLessThan(
            2 * narrow.cardWidth + ScreenDisplayPromptLayout.spacing, row,
            "two whole cards and some of the third, to say there is one"
        )
        XCTAssertGreaterThan(3 * narrow.cardWidth + 2 * ScreenDisplayPromptLayout.spacing, row)

        // The Duo's outer screen with the text size turned up.
        let largeText = ScreenDisplayPromptLayout(width: 382, cards: 3, typeScale: 1.6)
        XCTAssertTrue(largeText.scrolls)
        XCTAssertGreaterThanOrEqual(largeText.cardWidth, ScreenDisplayPromptLayout.minimumCard * 1.6)
        XCTAssertLessThanOrEqual(largeText.cardWidth, largeText.panelWidth - 2 * ScreenDisplayPromptLayout.padding)

        // No room for even one: a card is all the row there is.
        let sliver = ScreenDisplayPromptLayout(width: 120, cards: 3)
        XCTAssertTrue(sliver.scrolls)
        XCTAssertEqual(sliver.cardWidth, sliver.panelWidth - 2 * ScreenDisplayPromptLayout.padding)
        XCTAssertGreaterThanOrEqual(ScreenDisplayPromptLayout(width: 0, cards: 3).cardWidth, 0)
    }

    func testFewerCardsKeepThePanelWideEnoughForItsControls() {
        let two = ScreenDisplayPromptLayout(width: 382, cards: 2)
        XCTAssertFalse(two.scrolls)
        XCTAssertEqual(two.cardWidth, (338 - 6) / 2, accuracy: 0.001)

        let one = ScreenDisplayPromptLayout(width: 669, cards: 1)
        XCTAssertFalse(one.scrolls)
        XCTAssertEqual(one.cardWidth, ScreenDisplayPromptLayout.maximumCard)
        XCTAssertEqual(one.panelWidth, ScreenDisplayPromptLayout.minimumPanel)
    }

    func testADiagramHasTheCardsWidthAndABoundedHeight() {
        for width in duoWidths + [320] {
            let layout = ScreenDisplayPromptLayout(width: width, cards: 3)
            let diagram = layout.diagramSize
            XCTAssertEqual(diagram.width, layout.cardWidth - 2 * ScreenDisplayPromptLayout.cardPadding)
            XCTAssertGreaterThanOrEqual(diagram.height, 52)
            XCTAssertLessThanOrEqual(diagram.height, 88)
        }
    }

    // MARK: Diagrams

    /// A diagram on the Duo's outer screen (the smallest) and its inner one.
    private let diagramSizes = [CGSize(width: 92, height: 55), CGSize(width: 160, height: 88)]
    /// The Duo's outer screen, its inner one turned sideways, a tall phone
    /// and one turned sideways.
    private let viewerAspects: [CGFloat] = [466.0 / 678, 951.0 / 669, 402.0 / 874, 874.0 / 402]
    private let steps = 600

    private func scenes(_ choice: ScreenDisplayChoice, in size: CGSize, aspect: CGFloat) -> [ScreenDisplayDiagramScene] {
        (0...steps).map {
            ScreenDisplayDiagramScene(choice, in: size, viewerAspect: aspect, at: Double($0) / Double(steps))
        } + [ScreenDisplayDiagramScene(choice, in: size, viewerAspect: aspect, at: nil)]
    }

    private func assertClose(
        _ a: CGRect, _ b: CGRect, within tolerance: CGFloat = 0.001,
        _ message: String = "", file: StaticString = #filePath, line: UInt = #line
    ) {
        XCTAssertEqual(a.minX, b.minX, accuracy: tolerance, message, file: file, line: line)
        XCTAssertEqual(a.minY, b.minY, accuracy: tolerance, message, file: file, line: line)
        XCTAssertEqual(a.width, b.width, accuracy: tolerance, message, file: file, line: line)
        XCTAssertEqual(a.height, b.height, accuracy: tolerance, message, file: file, line: line)
    }

    private func close(_ a: CGRect, _ b: CGRect, within tolerance: CGFloat = 0.001) -> Bool {
        abs(a.minX - b.minX) <= tolerance && abs(a.minY - b.minY) <= tolerance
            && abs(a.width - b.width) <= tolerance && abs(a.height - b.height) <= tolerance
    }

    private func shape(_ rect: CGRect) -> CGFloat { rect.width / rect.height }

    func testEveryDiagramStaysInsideItsCardAtEveryMoment() {
        for size in diagramSizes {
            let bounds = CGRect(origin: .zero, size: size)
            for aspect in viewerAspects {
                for choice in ScreenDisplayChoice.allCases {
                    for scene in scenes(choice, in: size, aspect: aspect) {
                        let label = "\(choice) \(size) \(aspect)"
                        XCTAssertTrue(bounds.contains(scene.monitor), label)
                        XCTAssertTrue(bounds.contains(scene.phone), label)
                        XCTAssertTrue(bounds.contains(scene.foot), label)
                        XCTAssertFalse(scene.monitor.intersects(scene.phone), label)
                        XCTAssertEqual(shape(scene.monitor), ScreenDisplayDiagramScene.monitorAspect, accuracy: 0.001, label)
                        XCTAssertEqual(shape(scene.phone), aspect, accuracy: 0.001, label)

                        let slack = CGFloat(0.001)
                        XCTAssertTrue(
                            scene.monitor.insetBy(dx: -slack, dy: -slack).contains(scene.monitorDesktop.frame),
                            label
                        )
                        XCTAssertTrue(bounds.contains(scene.phoneDesktop.frame), label)
                        for desktop in [scene.monitorDesktop, scene.phoneDesktop] {
                            XCTAssertGreaterThan(desktop.scale, 0, label)
                            XCTAssertTrue((0...1).contains(desktop.opacity), label)
                            for window in desktop.windows {
                                XCTAssertTrue(desktop.frame.contains(window), "\(label): \(window) in \(desktop.frame)")
                            }
                        }
                    }
                }
            }
        }
    }

    func testMirrorShowsTheMonitorsDesktopSmallWithBars() {
        let size = diagramSizes[1]
        for progress in [nil, 0, 0.25, 0.5] as [Double?] {
            let scene = ScreenDisplayDiagramScene(.mirror, in: size, viewerAspect: viewerAspects[0], at: progress)
            XCTAssertEqual(scene.monitorDesktop.frame, scene.monitor, "the monitor is untouched")
            let small = scene.phoneDesktop.frame
            XCTAssertEqual(shape(small), ScreenDisplayDiagramScene.monitorAspect, accuracy: 0.001)
            XCTAssertEqual(small.width, scene.phone.width, accuracy: 0.001)
            XCTAssertLessThan(small.height, scene.phone.height * 0.6, "bars above and below")
            XCTAssertEqual(small.midY, scene.phone.midY, accuracy: 0.001)

            // The same picture, smaller: every window in the same place.
            let scale = small.width / scene.monitor.width
            XCTAssertEqual(scene.phoneDesktop.scale, scale, accuracy: 0.001)
            XCTAssertEqual(scene.monitorDesktop.windows.count, 2)
            for (big, little) in zip(scene.monitorDesktop.windows, scene.phoneDesktop.windows) {
                assertClose(
                    little,
                    CGRect(
                        x: small.minX + (big.minX - scene.monitor.minX) * scale,
                        y: small.minY + (big.minY - scene.monitor.minY) * scale,
                        width: big.width * scale, height: big.height * scale
                    )
                )
            }
        }
        // Something moves, so it reads as live.
        let rest = ScreenDisplayDiagramScene(.mirror, in: size, viewerAspect: viewerAspects[0], at: 0)
        let dragged = ScreenDisplayDiagramScene(.mirror, in: size, viewerAspect: viewerAspects[0], at: 0.5)
        XCTAssertNotEqual(rest.monitorDesktop.windows, dragged.monitorDesktop.windows)
        XCTAssertEqual(
            rest, ScreenDisplayDiagramScene(.mirror, in: size, viewerAspect: viewerAspects[0], at: nil),
            "still, it is at rest"
        )
    }

    func testFittedStartsAsAMirrorAndEndsWithThePhoneFilledAndBarsOnTheMonitor() {
        let size = diagramSizes[1]
        for aspect in viewerAspects {
            let mirror = ScreenDisplayDiagramScene(.mirror, in: size, viewerAspect: aspect, at: 0)
            let start = ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: aspect, at: 0)
            assertClose(start.monitorDesktop.frame, mirror.monitorDesktop.frame)
            assertClose(start.phoneDesktop.frame, mirror.phoneDesktop.frame)

            let still = ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: aspect, at: nil)
            XCTAssertEqual(
                still, ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: aspect, at: 0.5),
                "still, it is fitted"
            )
            assertClose(still.phoneDesktop.frame, still.phone, "\(aspect): the phone is filled")
            let onMonitor = still.monitorDesktop.frame
            XCTAssertEqual(shape(onMonitor), aspect, accuracy: 0.001, "\(aspect): the desktop is the phone's shape")
            XCTAssertLessThan(
                onMonitor.width * onMonitor.height, still.monitor.width * still.monitor.height * 0.95,
                "\(aspect): the monitor has bars"
            )
            XCTAssertEqual(onMonitor.midX, still.monitor.midX, accuracy: 0.001)
            XCTAssertEqual(onMonitor.midY, still.monitor.midY, accuracy: 0.001)
            XCTAssertEqual(still.monitorDesktop.windows.count, 2)
            XCTAssertEqual(still.phoneDesktop.windows.count, 2)
        }

        // On a tall phone the windows that sat side by side end one above the other.
        let wide = ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: viewerAspects[0], at: 0)
        XCTAssertLessThan(wide.monitorDesktop.windows[0].maxX, wide.monitorDesktop.windows[1].minX)
        let tall = ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: viewerAspects[0], at: nil)
        XCTAssertLessThan(tall.phoneDesktop.windows[0].maxY, tall.phoneDesktop.windows[1].minY)
        XCTAssertGreaterThan(
            tall.phoneDesktop.scale, wide.phoneDesktop.scale * 2,
            "fitted, everything on the phone is larger than mirrored"
        )
    }

    func testANewDisplayIsEmptyComesFromBehindTheMonitorAndFillsThePhone() {
        let size = diagramSizes[1]
        for aspect in viewerAspects {
            let all = scenes(.newDisplay, in: size, aspect: aspect)
            for scene in all {
                XCTAssertEqual(scene.monitorDesktop.frame, scene.monitor, "the monitor keeps its desktop")
                XCTAssertEqual(scene.monitorDesktop.windows.count, 2)
                XCTAssertTrue(scene.phoneDesktop.windows.isEmpty, "the new one is empty")
                XCTAssertEqual(shape(scene.phoneDesktop.frame), aspect, accuracy: 0.001)
            }
            let still = all[all.count - 1]
            assertClose(still.phoneDesktop.frame, still.phone)
            XCTAssertEqual(still.phoneDesktop.opacity, 1)
            let fitted = ScreenDisplayDiagramScene(.mirrorFitted, in: size, viewerAspect: aspect, at: nil)
            XCTAssertEqual(still.phoneDesktop.scale, fitted.phoneDesktop.scale, accuracy: 0.001)

            let moving = all.dropLast()
            XCTAssertTrue(
                moving.contains { close($0.phoneDesktop.frame, $0.phone) && $0.phoneDesktop.opacity > 0.999 },
                "it arrives"
            )
            // It appears while the monitor still covers it.
            let appearing = zip(moving, moving.dropFirst())
                .first { $0.phoneDesktop.opacity == 0 && $1.phoneDesktop.opacity > 0 }?.1
            XCTAssertNotNil(appearing)
            if let appearing {
                XCTAssertTrue(appearing.monitor.contains(appearing.phoneDesktop.frame))
            }
            // And is only ever between there and the phone.
            for scene in moving where scene.phoneDesktop.opacity > 0 {
                XCTAssertTrue(
                    scene.monitor.union(scene.phone).insetBy(dx: -0.001, dy: -0.001).contains(scene.phoneDesktop.frame)
                )
            }
        }
    }

    func testAppModeShowsOneFocusedWindowAndAppDockInThePhone() {
        let size = diagramSizes[1]
        for aspect in viewerAspects {
            let start = ScreenDisplayDiagramScene(.appMode, in: size, viewerAspect: aspect, at: 0)
            let mid = ScreenDisplayDiagramScene(.appMode, in: size, viewerAspect: aspect, at: 0.5)
            let still = ScreenDisplayDiagramScene(.appMode, in: size, viewerAspect: aspect, at: nil)

            XCTAssertEqual(start.monitorDesktop.frame, start.monitor)
            XCTAssertEqual(start.phoneDesktop.frame, start.phone)
            XCTAssertEqual(start.phoneDesktop.windows.count, 1)
            XCTAssertEqual(start.phoneDesktop.appDockIcons, 4)
            XCTAssertEqual(start, still)
            XCTAssertNotEqual(start.phoneDesktop.activeAppIndex, mid.phoneDesktop.activeAppIndex)
            XCTAssertNotEqual(start.phoneDesktop.windows, mid.phoneDesktop.windows)
        }
    }

    func testEveryLoopClosesAndNothingJumps() {
        let size = diagramSizes[1]
        // A sixtieth of a second apart at most, nothing moves more than this.
        let most = size.width * 0.02
        for aspect in viewerAspects {
            for choice in ScreenDisplayChoice.allCases {
                let loop = Array(scenes(choice, in: size, aspect: aspect).dropLast())
                // The end is the start, so going round is one more step like the rest.
                for (before, after) in zip(loop, loop.dropFirst() + [loop[0]]) {
                    let label = "\(choice) \(aspect)"
                    assertClose(before.monitorDesktop.frame, after.monitorDesktop.frame, within: most, label)
                    XCTAssertEqual(before.phoneDesktop.opacity, after.phoneDesktop.opacity, accuracy: 0.05, label)
                    for (a, b) in zip(before.monitorDesktop.windows, after.monitorDesktop.windows) {
                        assertClose(a, b, within: most, label)
                    }
                    // What can't be seen may be anywhere.
                    guard before.phoneDesktop.opacity > 0 || after.phoneDesktop.opacity > 0 else { continue }
                    assertClose(before.phoneDesktop.frame, after.phoneDesktop.frame, within: most, label)
                    for (a, b) in zip(before.phoneDesktop.windows, after.phoneDesktop.windows) {
                        assertClose(a, b, within: most, label)
                    }
                }
            }
        }
    }

    func testALoopTakesItsPeriodAndStartsAgain() {
        let period = ScreenDisplayDiagramScene.period
        XCTAssertEqual(ScreenDisplayDiagramScene.progress(at: 0), 0)
        XCTAssertEqual(ScreenDisplayDiagramScene.progress(at: period / 4), 0.25, accuracy: 0.0001)
        XCTAssertEqual(ScreenDisplayDiagramScene.progress(at: period * 1000 + period / 2), 0.5, accuracy: 0.0001)
        for time in stride(from: 0.0, to: 30, by: 0.37) {
            XCTAssertTrue((0..<1).contains(ScreenDisplayDiagramScene.progress(at: time)))
        }
    }

    func testADiagramWithNoRoomOrNoShapeIsStillADiagram() {
        for choice in ScreenDisplayChoice.allCases {
            let none = ScreenDisplayDiagramScene(choice, in: .zero, viewerAspect: 0.7, at: 0.5)
            XCTAssertTrue(none.monitor.isEmpty)
            XCTAssertTrue(none.monitorDesktop.windows.isEmpty)
            for aspect in [0, .infinity, .nan, -1] as [CGFloat] {
                let scene = ScreenDisplayDiagramScene(choice, in: diagramSizes[0], viewerAspect: aspect, at: 0.5)
                XCTAssertFalse(scene.phone.isEmpty, "\(aspect)")
                XCTAssertTrue(scene.phone.width.isFinite && scene.phone.height.isFinite, "\(aspect)")
            }
        }
    }
}

import SwiftUI
import Testing
import UIKit
@testable import OpenLess

struct AppDesignDynamicColorTests {
  @Test
  func dynamicColorsResolveOffMainThreadWithoutActorTrap() async {
    let colors: [Color] = await MainActor.run {
      [
        AppDesign.accent,
        AppDesign.accentSoft,
        AppDesign.canvas,
        AppDesign.surface,
        AppDesign.surfaceSecondary,
        AppDesign.surfaceTertiary,
        AppDesign.ink,
        AppDesign.inkSecondary,
        AppDesign.inkTertiary,
        AppDesign.cardBorder,
        AppDesign.separator,
        AppDesign.success,
        AppDesign.danger,
        AppDesign.teal,
      ]
    }
    let resolved = await Task.detached {
      let lightTraits = UITraitCollection(userInterfaceStyle: .light)
      let darkTraits = UITraitCollection(userInterfaceStyle: .dark)
      return colors.map { color in
        let ui = UIColor(color)
        return (
          ui.resolvedColor(with: lightTraits).cgColor.alpha,
          ui.resolvedColor(with: darkTraits).cgColor.alpha
        )
      }
    }.value
    #expect(resolved.count == 14)
    #expect(resolved.allSatisfy { $0.0 > 0 && $0.1 > 0 })
  }
}

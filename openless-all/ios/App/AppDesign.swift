import OpenLessShared
import SwiftUI
import UIKit

private nonisolated enum DynamicColorPalette {
  private static func rgba(
    dark: (CGFloat, CGFloat, CGFloat, CGFloat),
    light: (CGFloat, CGFloat, CGFloat, CGFloat)
  ) -> UIColor {
    UIColor { traits in
      let c = traits.userInterfaceStyle == .dark ? dark : light
      return UIColor(red: c.0 / 255, green: c.1 / 255, blue: c.2 / 255, alpha: c.3)
    }
  }

  static let accent = rgba(dark: (10, 132, 255, 1), light: (43, 94, 237, 1))
  static let accentSoft = rgba(dark: (10, 132, 255, 0.16), light: (43, 94, 237, 0.10))
  static let canvas = rgba(dark: (0, 0, 0, 1), light: (236, 238, 242, 1))
  static let surface = rgba(dark: (28, 28, 30, 1), light: (248, 249, 251, 1))
  static let surfaceSecondary = rgba(dark: (44, 44, 46, 1), light: (227, 230, 236, 1))
  static let surfaceTertiary = rgba(dark: (58, 58, 60, 1), light: (213, 217, 226, 1))
  static let ink = rgba(dark: (255, 255, 255, 1), light: (17, 24, 39, 1))
  static let inkSecondary = rgba(dark: (235, 235, 245, 0.60), light: (31, 41, 55, 0.62))
  static let inkTertiary = rgba(dark: (235, 235, 245, 0.30), light: (31, 41, 55, 0.36))
  static let cardBorder = rgba(dark: (255, 255, 255, 0.08), light: (15, 23, 42, 0.08))
  static let separator = rgba(dark: (84, 84, 88, 0.65), light: (31, 41, 55, 0.14))
  static let success = rgba(dark: (48, 209, 88, 1), light: (52, 199, 89, 1))
  static let danger = rgba(dark: (255, 69, 58, 1), light: (255, 59, 48, 1))
  static let teal = rgba(dark: (64, 203, 224, 1), light: (48, 176, 199, 1))
}

/// Unified design tokens aligned with `docs/design/mobile-design-summary.md` and
/// `docs/design/mobile-ui-wireframe.html` (Apple Liquid Glass + Flat 2D Dark Mode).
enum AppDesign {
  // MARK: - Brand & Semantic Colors

  static var accent: Color { Color(uiColor: DynamicColorPalette.accent) }
  static var accentSoft: Color { Color(uiColor: DynamicColorPalette.accentSoft) }
  static var canvas: Color { Color(uiColor: DynamicColorPalette.canvas) }
  static var surface: Color { Color(uiColor: DynamicColorPalette.surface) }
  static var surfaceSecondary: Color { Color(uiColor: DynamicColorPalette.surfaceSecondary) }
  static var surfaceTertiary: Color { Color(uiColor: DynamicColorPalette.surfaceTertiary) }
  static var ink: Color { Color(uiColor: DynamicColorPalette.ink) }
  static var inkSecondary: Color { Color(uiColor: DynamicColorPalette.inkSecondary) }
  static var inkTertiary: Color { Color(uiColor: DynamicColorPalette.inkTertiary) }
  static var cardBorder: Color { Color(uiColor: DynamicColorPalette.cardBorder) }
  static var separator: Color { Color(uiColor: DynamicColorPalette.separator) }
  static var success: Color { Color(uiColor: DynamicColorPalette.success) }
  static var danger: Color { Color(uiColor: DynamicColorPalette.danger) }
  static var teal: Color { Color(uiColor: DynamicColorPalette.teal) }

  static var manualGreen: Color {
    Color(red: 36 / 255, green: 168 / 255, blue: 92 / 255)
  }

  static var dictusBlue: Color {
    Color(red: 61 / 255, green: 126 / 255, blue: 255 / 255) // #3D7EFF
  }

  // MARK: - Spacing & Radii

  enum Space {
    static let page: CGFloat = 16
    static let section: CGFloat = 24
    static let card: CGFloat = 16
    static let item: CGFloat = 12
    static let dockClearance: CGFloat = 104
    static let searchBarClearance: CGFloat = 84
  }

  enum Radius {
    static let card: CGFloat = 24
    static let panel: CGFloat = 20
    static let sheet: CGFloat = 28
    static let control: CGFloat = 12
    static let tile: CGFloat = 12
    static let inner: CGFloat = 8
    static let chip: CGFloat = 6
  }

  enum Motion {
    static let spring = Animation.spring(response: 0.36, dampingFraction: 0.82)
    static let quickSpring = Animation.spring(response: 0.28, dampingFraction: 0.86)
    static let menuOpen = Animation.spring(response: 0.38, dampingFraction: 0.78)
    static let menuClose = Animation.spring(response: 0.27, dampingFraction: 0.90)
    static let gentle = Animation.easeOut(duration: 0.22)

    static func resolve(_ animation: Animation, reduceMotion: Bool) -> Animation {
      reduceMotion ? .easeOut(duration: 0.14) : animation
    }
  }
}

// MARK: - Persistent Shared Background (Iron Law 01 & 08)

/// Decoupled persistent background layer covering the full viewport and safe areas.
/// Light mode renders subtle sky-blue atmosphere over `#ECEEF2`; Dark mode renders pure flat `#000000`.
struct PersistentAppBackground: View {
  @Environment(\.colorScheme) private var colorScheme

  var body: some View {
    ZStack {
      AppDesign.canvas
      if colorScheme == .light {
        RadialGradient(
          colors: [
            Color(red: 43 / 255, green: 94 / 255, blue: 237 / 255).opacity(0.085),
            Color(red: 56 / 255, green: 189 / 255, blue: 248 / 255).opacity(0.045),
            Color.clear,
          ],
          center: UnitPoint(x: 0.5, y: 0.0),
          startRadius: 20,
          endRadius: 420
        )
      }
    }
    .ignoresSafeArea()
  }
}

// MARK: - Flat 2D Card Surface Modifier

struct FlatCardModifier: ViewModifier {
  var cornerRadius: CGFloat = AppDesign.Radius.card
  var padding: CGFloat = AppDesign.Space.card
  @Environment(\.colorScheme) private var colorScheme

  func body(content: Content) -> some View {
    content
      .padding(padding)
      .background(
        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
          .fill(AppDesign.surface)
      )
      .overlay(
        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
          .strokeBorder(AppDesign.cardBorder, lineWidth: 0.5)
      )
      .shadow(
        color: colorScheme == .dark ? .clear : Color.black.opacity(0.04),
        radius: colorScheme == .dark ? 0 : 10,
        x: 0,
        y: colorScheme == .dark ? 0 : 2
      )
  }
}

extension View {
  func flatCard(cornerRadius: CGFloat = AppDesign.Radius.card, padding: CGFloat = AppDesign.Space.card) -> some View {
    modifier(FlatCardModifier(cornerRadius: cornerRadius, padding: padding))
  }

  /// Applies SwiftUI's native soft scroll edge effect on iOS 26+ (zero hard divider lines).
  @ViewBuilder
  func softScrollEdges(_ edges: Edge.Set = [.top, .bottom]) -> some View {
    if #available(iOS 26.0, *) {
      self.scrollEdgeEffectStyle(.soft, for: edges)
    } else {
      self
    }
  }

  /// Hides the default NavigationStack background so the persistent shared background shines through.
  @ViewBuilder
  func transparentNavigationCanvas() -> some View {
    self
      .scrollContentBackground(.hidden)
      .background(Color.clear)
  }

  @ViewBuilder
  func sheetCornerRadius(_ radius: CGFloat) -> some View {
    if #available(iOS 16.4, *) {
      self.presentationCornerRadius(radius)
    } else {
      self
    }
  }
}

// MARK: - Interface Preferences Modifier

struct InterfacePreferenceModifier: ViewModifier {
  @ObservedObject var preferences: InterfacePreferences

  func body(content: Content) -> some View {
    content
      .environment(\.locale, preferences.locale)
      .preferredColorScheme(preferences.colorScheme)
  }
}

// MARK: - Brand Logo & Haptics

struct OpenLessBrandMark: View {
  var size: CGFloat = 34

  var body: some View {
    Group {
      if let uiImage = UIImage(named: "OpenLessBrand") {
        Image(uiImage: uiImage)
          .resizable()
          .scaledToFit()
      } else {
        Image(systemName: "waveform.circle.fill")
          .resizable()
          .scaledToFit()
          .foregroundStyle(AppDesign.accent)
      }
    }
    .frame(width: size, height: size)
    .clipShape(RoundedRectangle(cornerRadius: size >= 40 ? AppDesign.Radius.tile : AppDesign.Radius.inner, style: .continuous))
  }
}

enum AppHaptics {
  static func selection() {
    let gen = UISelectionFeedbackGenerator()
    gen.selectionChanged()
  }

  static func impact(_ style: UIImpactFeedbackGenerator.FeedbackStyle = .light) {
    let gen = UIImpactFeedbackGenerator(style: style)
    gen.impactOccurred()
  }

  static func notify(_ type: UINotificationFeedbackGenerator.FeedbackType) {
    let gen = UINotificationFeedbackGenerator()
    gen.notificationOccurred(type)
  }
}

// MARK: - Reusable Flat 2D Section & Row Components

struct FlatSectionHeader: View {
  let title: String
  var trailing: String? = nil

  var body: some View {
    HStack(alignment: .firstTextBaseline) {
      Text(title)
        .font(.footnote.weight(.semibold))
        .foregroundStyle(AppDesign.inkSecondary)
      Spacer()
      if let trailing {
        Text(trailing)
          .font(.footnote)
          .foregroundStyle(AppDesign.inkTertiary)
      }
    }
    .padding(.horizontal, 6)
    .padding(.bottom, 6)
  }
}

struct FlatGroupContainer<Content: View>: View {
  @ViewBuilder let content: Content
  @Environment(\.colorScheme) private var colorScheme

  var body: some View {
    VStack(spacing: 0) {
      content
    }
    .background(
      RoundedRectangle(cornerRadius: AppDesign.Radius.card, style: .continuous)
        .fill(AppDesign.surface)
    )
    .overlay(
      RoundedRectangle(cornerRadius: AppDesign.Radius.card, style: .continuous)
        .strokeBorder(AppDesign.cardBorder, lineWidth: 0.5)
    )
    .clipShape(RoundedRectangle(cornerRadius: AppDesign.Radius.card, style: .continuous))
    .shadow(
      color: colorScheme == .dark ? .clear : Color.black.opacity(0.035),
      radius: colorScheme == .dark ? 0 : 8,
      x: 0,
      y: colorScheme == .dark ? 0 : 2
    )
  }
}

struct FlatRowDivider: View {
  var leadingInset: CGFloat = 16
  var body: some View {
    Rectangle()
      .fill(AppDesign.separator.opacity(0.45))
      .frame(height: 0.5)
      .padding(.leading, leadingInset)
  }
}

struct FlatEmptyStateView: View {
  let icon: String
  let title: String
  var subtitle: String? = nil
  var actionTitle: String? = nil
  var action: (() -> Void)? = nil

  var body: some View {
    VStack(spacing: 12) {
      Image(systemName: icon)
        .font(.system(size: 34, weight: .light))
        .foregroundStyle(AppDesign.inkTertiary)
        .padding(.bottom, 2)
      Text(title)
        .font(.headline)
        .foregroundStyle(AppDesign.ink)
      if let subtitle {
        Text(subtitle)
          .font(.subheadline)
          .foregroundStyle(AppDesign.inkSecondary)
          .multilineTextAlignment(.center)
          .fixedSize(horizontal: false, vertical: true)
      }
      if let actionTitle, let action {
        Button(action: action) {
          Text(actionTitle)
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 18)
            .padding(.vertical, 10)
            .background(Capsule().fill(AppDesign.accent))
        }
        .buttonStyle(.plain)
        .padding(.top, 4)
      }
    }
    .frame(maxWidth: .infinity)
    .padding(.vertical, 44)
    .padding(.horizontal, 24)
  }
}

import Foundation
import SwiftData
import SwiftUI

enum DashboardProductivityPeriod: String, CaseIterable, Identifiable, Sendable {
    case lastSevenDays
    case lastThirtyDays
    case thisYear
    case allTime

    static let modelPerformanceStorageKey = "modelPerfPanelFilter"

    var id: Self { self }

    var pickerTitle: LocalizedStringKey {
        switch self {
        case .lastSevenDays: return "Last 7 Days"
        case .lastThirtyDays: return "Last 30 Days"
        case .thisYear: return "This Year"
        case .allTime: return "All Time"
        }
    }

    var chartTitle: LocalizedStringKey {
        switch self {
        case .lastSevenDays: return "Weekly Productivity"
        case .lastThirtyDays: return "Monthly Productivity"
        case .thisYear: return "Yearly Productivity"
        case .allTime: return "All-Time Productivity"
        }
    }

    var modelPerformanceStorageValue: String {
        switch self {
        case .lastSevenDays: return "Last 7 Days"
        case .lastThirtyDays: return "Last 30 Days"
        case .thisYear: return "This Year"
        case .allTime: return "All Time"
        }
    }

    init(modelPerformanceStorageValue: String) {
        if modelPerformanceStorageValue == Self.lastSevenDays.modelPerformanceStorageValue ||
            modelPerformanceStorageValue == Self.lastSevenDays.rawValue {
            self = .lastSevenDays
        } else if modelPerformanceStorageValue == Self.lastThirtyDays.modelPerformanceStorageValue ||
            modelPerformanceStorageValue == Self.lastThirtyDays.rawValue {
            self = .lastThirtyDays
        } else if modelPerformanceStorageValue == Self.thisYear.modelPerformanceStorageValue ||
            modelPerformanceStorageValue == Self.thisYear.rawValue {
            self = .thisYear
        } else if modelPerformanceStorageValue == Self.allTime.modelPerformanceStorageValue ||
            modelPerformanceStorageValue == Self.allTime.rawValue {
            self = .allTime
        } else {
            self = .lastSevenDays
        }
    }

    func startDate(now: Date, calendar: Calendar) -> Date? {
        let todayStart = calendar.startOfDay(for: now)

        switch self {
        case .lastSevenDays:
            return calendar.date(byAdding: .day, value: -6, to: todayStart) ?? todayStart
        case .lastThirtyDays:
            return calendar.date(byAdding: .day, value: -29, to: todayStart) ?? todayStart
        case .thisYear:
            return calendar.dateInterval(of: .year, for: now)?.start
        case .allTime:
            return nil
        }
    }

    var sessionMetricPredicate: Predicate<SessionMetric>? {
        let now = Date()
        let calendar = DashboardPeriodWindows.dashboardCalendar()
        guard let start = startDate(now: now, calendar: calendar) else {
            return nil
        }

        return #Predicate<SessionMetric> { metric in
            metric.timestamp >= start
        }
    }
}

struct DashboardPeriodWindows {
    let now: Date
    let calendar: Calendar
    let recentSevenDayInterval: DateInterval
    let recentThirtyDayInterval: DateInterval
    let thisYearInterval: DateInterval
    let previousSevenDayInterval: DateInterval
    let thisYearStart: Date

    init(now: Date = Date(), calendar: Calendar = Self.dashboardCalendar()) {
        self.now = now
        self.calendar = calendar

        let todayStart = calendar.startOfDay(for: now)
        let recentSevenDayStart = calendar.date(byAdding: .day, value: -6, to: todayStart) ?? todayStart
        let recentThirtyDayStart = calendar.date(byAdding: .day, value: -29, to: todayStart) ?? todayStart
        let thisYearStart = calendar.dateInterval(of: .year, for: now)?.start ?? now
        let previousSevenDayStart = calendar.date(byAdding: .day, value: -7, to: recentSevenDayStart) ?? recentSevenDayStart

        self.thisYearStart = thisYearStart
        self.recentSevenDayInterval = DateInterval(start: recentSevenDayStart, end: now)
        self.recentThirtyDayInterval = DateInterval(start: recentThirtyDayStart, end: now)
        self.thisYearInterval = DateInterval(start: thisYearStart, end: now)
        self.previousSevenDayInterval = DateInterval(start: previousSevenDayStart, end: recentSevenDayStart)
    }

    static func dashboardCalendar() -> Calendar {
        var calendar = Calendar.current
        calendar.timeZone = .current
        calendar.firstWeekday = 2
        return calendar
    }
}

struct DashboardMetricTotals: Equatable, Sendable {
    var count: Int = 0
    var words: Int = 0
    var duration: TimeInterval = 0
}

struct DashboardProductivityPoint: Equatable, Identifiable, Sendable {
    var id: Date { date }
    let date: Date
    let label: String
    let accessibilityLabel: String
    var words: Int = 0
}

enum DashboardModelUsageKind: String, Sendable {
    case transcription
    case enhancement
}

struct DashboardModelUsageSummary: Equatable, Identifiable, Sendable {
    var id: String { "\(kind.rawValue)-\(name)" }
    let kind: DashboardModelUsageKind
    let name: String
    let sessionCount: Int
    let averageDuration: TimeInterval?
}

extension Sequence where Element == DashboardModelUsageSummary {
    func sortedForDashboardDisplay() -> [DashboardModelUsageSummary] {
        sorted { lhs, rhs in
            if lhs.sessionCount == rhs.sessionCount {
                return lhs.name.localizedCaseInsensitiveCompare(rhs.name) == .orderedAscending
            }

            return lhs.sessionCount > rhs.sessionCount
        }
    }
}

struct DashboardHourlyActivityPoint: Equatable, Identifiable, Sendable {
    var id: Int { hour }
    let hour: Int
    let wordCount: Int
    let sessionCount: Int
}

struct DashboardPeakHoursSummary: Equatable, Sendable {
    static let empty = DashboardPeakHoursSummary(
        startHour: 0,
        endHour: 2,
        wordCount: 0,
        sessionCount: 0,
        hourlyActivity: (0..<24).map { hour in
            DashboardHourlyActivityPoint(hour: hour, wordCount: 0, sessionCount: 0)
        }
    )

    let startHour: Int
    let endHour: Int
    let wordCount: Int
    let sessionCount: Int
    let hourlyActivity: [DashboardHourlyActivityPoint]

    var hasData: Bool {
        wordCount > 0 || sessionCount > 0
    }
}

struct DashboardStatsSummary: Equatable, Sendable {
    static let empty = DashboardStatsSummary()

    var totalCount: Int = 0
    var totalWords: Int = 0
    var totalDuration: TimeInterval = 0
    var recentSevenDayCount: Int = 0
    var recentSevenDayWords: Int = 0
    var recentSevenDayDuration: TimeInterval = 0
    var previousSevenDayCount: Int = 0
    var previousSevenDayWords: Int = 0
    var previousSevenDayDuration: TimeInterval = 0
    var lastThirtyDayCount: Int = 0
    var lastThirtyDayWords: Int = 0
    var lastThirtyDayDuration: TimeInterval = 0
    var thisYearCount: Int = 0
    var thisYearWords: Int = 0
    var thisYearDuration: TimeInterval = 0
    var lastSevenDayProductivity: [DashboardProductivityPoint] = []
    var lastThirtyDayProductivity: [DashboardProductivityPoint] = []
    var thisYearProductivity: [DashboardProductivityPoint] = []
    var allTimeProductivity: [DashboardProductivityPoint] = []
    var lastSevenDayModelUsage: [DashboardModelUsageSummary] = []
    var lastThirtyDayModelUsage: [DashboardModelUsageSummary] = []
    var thisYearModelUsage: [DashboardModelUsageSummary] = []
    var allTimeModelUsage: [DashboardModelUsageSummary] = []
    var lastSevenDayPeakHours: DashboardPeakHoursSummary = .empty
    var lastThirtyDayPeakHours: DashboardPeakHoursSummary = .empty
    var thisYearPeakHours: DashboardPeakHoursSummary = .empty
    var allTimePeakHours: DashboardPeakHoursSummary = .empty
}

extension DashboardStatsSummary {
    var total: DashboardMetricTotals {
        DashboardMetricTotals(count: totalCount, words: totalWords, duration: totalDuration)
    }

    var recentSevenDays: DashboardMetricTotals {
        DashboardMetricTotals(
            count: recentSevenDayCount,
            words: recentSevenDayWords,
            duration: recentSevenDayDuration
        )
    }

    var previousSevenDays: DashboardMetricTotals {
        DashboardMetricTotals(
            count: previousSevenDayCount,
            words: previousSevenDayWords,
            duration: previousSevenDayDuration
        )
    }

    func totals(for period: DashboardProductivityPeriod) -> DashboardMetricTotals {
        switch period {
        case .lastSevenDays:
            return recentSevenDays
        case .lastThirtyDays:
            return DashboardMetricTotals(
                count: lastThirtyDayCount,
                words: lastThirtyDayWords,
                duration: lastThirtyDayDuration
            )
        case .thisYear:
            return DashboardMetricTotals(
                count: thisYearCount,
                words: thisYearWords,
                duration: thisYearDuration
            )
        case .allTime:
            return total
        }
    }

    func productivity(for period: DashboardProductivityPeriod) -> [DashboardProductivityPoint] {
        switch period {
        case .lastSevenDays:
            return lastSevenDayProductivity
        case .lastThirtyDays:
            return lastThirtyDayProductivity
        case .thisYear:
            return thisYearProductivity
        case .allTime:
            return allTimeProductivity
        }
    }

    func modelUsage(for period: DashboardProductivityPeriod) -> [DashboardModelUsageSummary] {
        switch period {
        case .lastSevenDays:
            return lastSevenDayModelUsage
        case .lastThirtyDays:
            return lastThirtyDayModelUsage
        case .thisYear:
            return thisYearModelUsage
        case .allTime:
            return allTimeModelUsage
        }
    }

    func peakHours(for period: DashboardProductivityPeriod) -> DashboardPeakHoursSummary {
        switch period {
        case .lastSevenDays:
            return lastSevenDayPeakHours
        case .lastThirtyDays:
            return lastThirtyDayPeakHours
        case .thisYear:
            return thisYearPeakHours
        case .allTime:
            return allTimePeakHours
        }
    }
}

enum DashboardTimeSaving {
    private static let averageTypingSpeedWordsPerMinute: Double = 40

    static func estimatedTypingTime(words: Int) -> TimeInterval {
        let estimatedTypingTimeInMinutes = Double(words) / averageTypingSpeedWordsPerMinute
        return estimatedTypingTimeInMinutes * 60
    }

    static func timeSaved(words: Int, duration: TimeInterval) -> TimeInterval {
        max(estimatedTypingTime(words: words) - duration, 0)
    }
}

enum DashboardProgressBenchmark {
    enum Equivalence {
        case matched(title: String, author: String)
        case repeated(title: String, author: String, count: Int)
        case remaining(words: Int, title: String, author: String)
    }

    private struct Milestone {
        let title: LocalizedStringResource
        // The author's surname in the genitive (Polish) — exactly in the form it takes
        // next to the title: „«Lalka» Prusa" (Prus's «The Doll»), „«Nad Niemnem» Orzeszkowej" (Orzeszkowa's «On the Niemen»).
        let author: String
        // English UI: published English title and the author's surname in
        // the nominative ("The Doll by Prus").
        let englishTitle: String
        let englishAuthor: String
        let wordCount: Int

        private static var isPolish: Bool {
            (Bundle.main.preferredLocalizations.first ?? "en").hasPrefix("pl")
        }

        var localizedTitle: String {
            Self.isPolish ? String(localized: title) : englishTitle
        }

        var localizedAuthor: String {
            Self.isPolish ? author : englishAuthor
        }
    }

    // The Polish canon of school readings, ascending. Lengths are approximate (an estimate based on
    // page count × ~250-300 words/page) — a gadget, not bibliographic data.
    private static let repeatBenchmark = Milestone(
        title: "Trylogia",
        author: "Sienkiewicza",
        englishTitle: "The Trilogy",
        englishAuthor: "Sienkiewicz",
        wordCount: 650_000
    )

    private static let oneTimeMilestones = [
        Milestone(title: "Zemsta", author: "Fredry", englishTitle: "Revenge", englishAuthor: "Fredro", wordCount: 18_000),
        Milestone(title: "Ferdydurke", author: "Gombrowicza", englishTitle: "Ferdydurke", englishAuthor: "Gombrowicz", wordCount: 75_000),
        Milestone(title: "Quo Vadis", author: "Sienkiewicza", englishTitle: "Quo Vadis", englishAuthor: "Sienkiewicz", wordCount: 150_000),
        Milestone(title: "Nad Niemnem", author: "Orzeszkowej", englishTitle: "On the Niemen", englishAuthor: "Orzeszkowa", wordCount: 210_000),
        Milestone(title: "Lalka", author: "Prusa", englishTitle: "The Doll", englishAuthor: "Prus", wordCount: 340_000),
        Milestone(title: "Chłopi", author: "Reymonta", englishTitle: "The Peasants", englishAuthor: "Reymont", wordCount: 450_000)
    ]

    static func equivalence(for words: Int) -> Equivalence {
        if words >= repeatBenchmark.wordCount {
            let wholeMultiple = words / repeatBenchmark.wordCount

            if wholeMultiple >= 2 {
                return .repeated(title: repeatBenchmark.localizedTitle, author: repeatBenchmark.localizedAuthor, count: wholeMultiple)
            }

            return .matched(title: repeatBenchmark.localizedTitle, author: repeatBenchmark.localizedAuthor)
        }

        if let milestone = oneTimeMilestones.last(where: { words >= $0.wordCount }) {
            return .matched(title: milestone.localizedTitle, author: milestone.localizedAuthor)
        }

        guard let firstMilestone = oneTimeMilestones.first else {
            return .remaining(words: 0, title: "", author: "")
        }

        let remainingWords = firstMilestone.wordCount - words
        return .remaining(words: remainingWords, title: firstMilestone.localizedTitle, author: firstMilestone.localizedAuthor)
    }
}

final class DashboardStatsCache: @unchecked Sendable {
    static let shared = DashboardStatsCache()

    private let lock = NSLock()
    private var summary: DashboardStatsSummary?

    private init() {}

    func currentSummary() -> DashboardStatsSummary? {
        lock.lock()
        defer { lock.unlock() }
        return summary
    }

    func update(_ summary: DashboardStatsSummary) {
        lock.lock()
        self.summary = summary
        lock.unlock()
    }
}

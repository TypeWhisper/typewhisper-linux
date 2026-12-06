// The settings backup of the macOS app, as `SettingsBackupExporter.swift`
// writes and reads it: its DTOs and the Codable types they use, copied from
// the macOS sources without their app logic.
//
//   swift mac_backup.swift write <file>   writes the fixture the tests read
//   swift mac_backup.swift check <file>   reads a backup as the macOS app does
//                                          and prints what it holds
//
// Run it on a Mac from `crates/typewhisper`:
//   swift tools/mac_backup.swift write tests/fixtures/mac-backup.json

import Foundation

// MARK: - Types the DTOs use (Models/Workflow.swift, Models/DictionaryEntry.swift,
// Models/HistoryLLMUsage.swift, Services/HotkeyService.swift)

struct UnifiedHotkey: Equatable, Hashable, Codable {
    let keyCode: UInt16
    let modifierFlags: UInt
    let isFn: Bool
    let isDoubleTap: Bool
    let modifierKeyCodes: Set<UInt16>
    let mouseButton: UInt16?

    init(keyCode: UInt16, modifierFlags: UInt, isFn: Bool, isDoubleTap: Bool = false) {
        self.keyCode = keyCode
        self.modifierFlags = modifierFlags
        self.isFn = isFn
        self.isDoubleTap = isDoubleTap
        self.modifierKeyCodes = []
        self.mouseButton = nil
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        keyCode = try container.decode(UInt16.self, forKey: .keyCode)
        modifierFlags = try container.decode(UInt.self, forKey: .modifierFlags)
        isFn = try container.decode(Bool.self, forKey: .isFn)
        isDoubleTap = try container.decodeIfPresent(Bool.self, forKey: .isDoubleTap) ?? false
        modifierKeyCodes = try container.decodeIfPresent(Set<UInt16>.self, forKey: .modifierKeyCodes) ?? []
        mouseButton = try container.decodeIfPresent(UInt16.self, forKey: .mouseButton)
    }
}

enum WorkflowTemplate: String, Codable {
    case cleanedText, translation, emailReply, meetingNotes, checklist, json, summary, dictation, custom
}

enum WorkflowTriggerKind: String, Codable {
    case app, website, hotkey, global, manual
}

enum WorkflowHotkeyBehavior: String, Codable {
    case startDictation, processSelectedText
}

struct WorkflowTrigger: Codable, Equatable {
    let kind: WorkflowTriggerKind
    var appBundleIdentifiers: [String]
    var websitePatterns: [String]
    var hotkeys: [UnifiedHotkey]
    var hotkeyBehavior: WorkflowHotkeyBehavior
    var excludedAppBundleIdentifiers: [String]
    var excludedWebsitePatterns: [String]

    init(
        kind: WorkflowTriggerKind,
        appBundleIdentifiers: [String] = [],
        websitePatterns: [String] = [],
        hotkeys: [UnifiedHotkey] = [],
        hotkeyBehavior: WorkflowHotkeyBehavior = .startDictation,
        excludedAppBundleIdentifiers: [String] = [],
        excludedWebsitePatterns: [String] = []
    ) {
        self.kind = kind
        self.appBundleIdentifiers = appBundleIdentifiers
        self.websitePatterns = websitePatterns
        self.hotkeys = hotkeys
        self.hotkeyBehavior = hotkeyBehavior
        self.excludedAppBundleIdentifiers = excludedAppBundleIdentifiers
        self.excludedWebsitePatterns = excludedWebsitePatterns
    }

    private enum CodingKeys: String, CodingKey {
        case kind, appBundleIdentifiers, websitePatterns, hotkeys, hotkeyBehavior
        case excludedAppBundleIdentifiers, excludedWebsitePatterns
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        kind = try container.decode(WorkflowTriggerKind.self, forKey: .kind)
        appBundleIdentifiers = try container.decodeIfPresent([String].self, forKey: .appBundleIdentifiers) ?? []
        websitePatterns = try container.decodeIfPresent([String].self, forKey: .websitePatterns) ?? []
        hotkeys = try container.decodeIfPresent([UnifiedHotkey].self, forKey: .hotkeys) ?? []
        hotkeyBehavior = try container.decodeIfPresent(WorkflowHotkeyBehavior.self, forKey: .hotkeyBehavior) ?? .startDictation
        excludedAppBundleIdentifiers = try container.decodeIfPresent([String].self, forKey: .excludedAppBundleIdentifiers) ?? []
        excludedWebsitePatterns = try container.decodeIfPresent([String].self, forKey: .excludedWebsitePatterns) ?? []
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(kind, forKey: .kind)
        try container.encode(appBundleIdentifiers, forKey: .appBundleIdentifiers)
        try container.encode(websitePatterns, forKey: .websitePatterns)
        try container.encode(hotkeys, forKey: .hotkeys)
        try container.encode(hotkeyBehavior, forKey: .hotkeyBehavior)
        if !excludedAppBundleIdentifiers.isEmpty {
            try container.encode(excludedAppBundleIdentifiers, forKey: .excludedAppBundleIdentifiers)
        }
        if !excludedWebsitePatterns.isEmpty {
            try container.encode(excludedWebsitePatterns, forKey: .excludedWebsitePatterns)
        }
    }
}

struct WorkflowBehavior: Codable, Equatable {
    var settings: [String: String]
    var fineTuning: String
    var providerId: String?
    var cloudModel: String?
    var effortId: String?
    var transcriptionEngineId: String?
    var transcriptionModelId: String?
    var microphoneBoostOverride: Bool?
    var microphoneGainModeRaw: String?
    var inlineCommandsEnabled: Bool?
    var temperatureModeRaw: String?
    var temperatureValue: Double?
    var segmentedPostProcessingEnabled: Bool?
    var screenContextEnabled: Bool?
}

struct WorkflowOutput: Codable, Equatable {
    var format: String?
    var autoEnter: Bool
    var autoEnterModeRaw: String?
    var targetActionPluginId: String?
    var numberNormalizationModeRaw: String?
}

enum DictionaryEntryType: String, Codable {
    case term, correction
}

enum DictionaryEntrySource: String, Codable {
    case manual, autoLearned
}

struct HistoryLLMUsage: Codable, Equatable {
    struct Entry: Codable, Equatable {
        var providerId: String
        var providerName: String?
        var model: String?
        var requestCount: Int
        var inputTokens: Int?
        var outputTokens: Int?
    }

    var entries: [Entry]
}

// MARK: - The DTOs (Services/SettingsBackupExporter.swift)

struct WorkflowDTO: Codable {
    let name: String
    let isEnabled: Bool
    let sortOrder: Int
    let template: WorkflowTemplate
    let trigger: WorkflowTrigger
    let behavior: WorkflowBehavior
    let output: WorkflowOutput
}

struct DictionaryEntryDTO: Codable {
    let type: DictionaryEntryType
    let original: String
    let replacement: String?
    let caseSensitive: Bool
    let isRegex: Bool?
    let isEnabled: Bool
    let ctcMinSimilarity: Float?
    let source: DictionaryEntrySource
}

struct SnippetDTO: Codable {
    let trigger: String
    let replacement: String
    let caseSensitive: Bool
    let isEnabled: Bool
}

struct PromptActionDTO: Codable {
    let localId: String
    let name: String
    let prompt: String
    let icon: String
    let isEnabled: Bool
    let providerType: String?
    let cloudModel: String?
    let temperatureModeRaw: String
    let temperatureValue: Double?
    let targetActionPluginId: String?
}

struct ProfileDTO: Codable {
    let name: String
    let isEnabled: Bool
    let priority: Int
    let bundleIdentifiers: [String]
    let urlPatterns: [String]
    let inputLanguage: String?
    let translationEnabled: Bool?
    let translationTargetLanguage: String?
    let selectedTask: String?
    let engineOverride: String?
    let cloudModelOverride: String?
    let promptActionId: String?
    let memoryEnabled: Bool
    let outputFormat: String?
    let hotkey: UnifiedHotkey?
    let inlineCommandsEnabled: Bool
    let autoEnterEnabled: Bool
}

struct PluginDTO: Codable {
    let id: String
    let name: String
    let version: String
    let wasEnabled: Bool
}

struct HistoryEntryDTO: Codable {
    let timestamp: Date
    let rawText: String
    let finalText: String
    let appName: String?
    let appBundleIdentifier: String?
    let appURL: String?
    let durationSeconds: Double
    let language: String?
    let engineUsed: String
    let modelUsed: String?
    let pipelineSteps: [String]
    var llmUsage: HistoryLLMUsage? = nil
}

struct PreferencesDTO: Codable {
    var selectedLanguage: String? = nil
    var selectedTask: String? = nil
    var translationEnabled: Bool? = nil
    var translationTargetLanguage: String? = nil
    var showMenuBarIcon: Bool? = nil
    var dockIconBehaviorWhenMenuBarHidden: String? = nil
    var audioDuckingEnabled: Bool? = nil
    var audioDuckingLevel: Double? = nil
    var soundFeedbackEnabled: Bool? = nil
    var soundFeedbackVolume: Double? = nil
    var soundRecordingStarted: String? = nil
    var soundTranscriptionSuccess: String? = nil
    var soundError: String? = nil
    var indicatorStyle: String? = nil
    var indicatorTheme: String? = nil
    var indicatorVisibleInScreenCaptures: Bool? = nil
    var indicatorTranscriptPreviewEnabled: Bool? = nil
    var liveFieldTranscriptEnabled: Bool? = nil
    var indicatorTranscriptPreviewFontSizeOffset: Int? = nil
    var preserveClipboard: Bool? = nil
    var terminalAppBundleIdentifiers: [String]? = nil
    var transcriptionNumberNormalizationEnabled: Bool? = nil
    var transcriptionNumberNormalizationMinimumValue: Int? = nil
    var mediaPauseEnabled: Bool? = nil
    var transcribeShortQuietClipsAggressively: Bool? = nil
    var microphoneBoostEnabled: Bool? = nil
    var microphoneGainMode: String? = nil
    var microphoneManualGainDB: Double? = nil
    var cancellationBehavior: String? = nil
    var requireSecondEscapeToCancelRecording: Bool? = nil
    var dictationRecoveryLanguage: String? = nil
    var dictationRecoveryAutomaticFallbackEnabled: Bool? = nil
    var dictationRecoveryHedgeEnabled: Bool? = nil
    var dictationRecoveryHedgeThresholdSeconds: Double? = nil
    var dictationRecoveryRetentionDays: Int? = nil
    var fileTranscriptionLanguage: String? = nil
    var recorderMicEnabled: Bool? = nil
    var recorderSystemAudioEnabled: Bool? = nil
    var recorderOutputFormat: String? = nil
    var recorderTranscriptionEnabled: Bool? = nil
    var recorderLivePreviewEnabled: Bool? = nil
    var recorderMicDuckingMode: String? = nil
    var recorderTrackMode: String? = nil
}

struct SettingsBackup: Codable {
    let schemaVersion: Int
    let exportedAt: Date
    let appVersion: String
    let workflows: [WorkflowDTO]
    let dictionaryEntries: [DictionaryEntryDTO]
    let snippets: [SnippetDTO]
    let promptActions: [PromptActionDTO]
    let profiles: [ProfileDTO]
    let hotkeys: [String: [UnifiedHotkey]]
    let plugins: [PluginDTO]
    let history: [HistoryEntryDTO]
    let updateChannel: String?
    let preferences: PreferencesDTO
}

// MARK: - The fixture

func date(_ text: String) -> Date {
    ISO8601DateFormatter().date(from: text)!
}

func fixture() -> SettingsBackup {
    // Command-Shift-D, as the macOS app stores it.
    let hotkey = UnifiedHotkey(keyCode: 2, modifierFlags: 1_179_648, isFn: false)
    return SettingsBackup(
        schemaVersion: 1,
        exportedAt: date("2026-12-05T09:30:00Z"),
        appVersion: "1.4.0",
        workflows: [
            WorkflowDTO(
                name: "Mail Reply",
                isEnabled: true,
                sortOrder: 0,
                template: .emailReply,
                trigger: WorkflowTrigger(kind: .app, appBundleIdentifiers: ["com.apple.mail", "org.gnome.Evolution"]),
                behavior: WorkflowBehavior(
                    settings: ["writingTone": "formal"],
                    fineTuning: "Sign with my first name.",
                    providerId: "com.typewhisper.groq",
                    cloudModel: "llama-3.3-70b-versatile",
                    microphoneBoostOverride: true,
                    temperatureModeRaw: "custom",
                    temperatureValue: 0.4
                ),
                output: WorkflowOutput(format: "plainText", autoEnter: false, autoEnterModeRaw: "never")
            ),
            WorkflowDTO(
                name: "Translate to English",
                isEnabled: false,
                sortOrder: 1,
                template: .translation,
                trigger: WorkflowTrigger(kind: .hotkey, hotkeys: [hotkey], hotkeyBehavior: .processSelectedText),
                behavior: WorkflowBehavior(settings: ["targetLanguage": "en"], fineTuning: ""),
                output: WorkflowOutput(autoEnter: true, targetActionPluginId: "com.example.notes-action")
            ),
            WorkflowDTO(
                name: "Clean Everything",
                isEnabled: true,
                sortOrder: 2,
                template: .cleanedText,
                trigger: WorkflowTrigger(kind: .global, excludedAppBundleIdentifiers: ["com.apple.Terminal"]),
                behavior: WorkflowBehavior(settings: [:], fineTuning: ""),
                output: WorkflowOutput(autoEnter: false, numberNormalizationModeRaw: "disabled")
            ),
        ],
        dictionaryEntries: [
            DictionaryEntryDTO(type: .term, original: "TypeWhisper", replacement: nil, caseSensitive: true,
                               isRegex: false, isEnabled: true, ctcMinSimilarity: 0.75, source: .manual),
            DictionaryEntryDTO(type: .correction, original: "type whisper", replacement: "TypeWhisper",
                               caseSensitive: false, isRegex: false, isEnabled: true, ctcMinSimilarity: nil, source: .autoLearned),
            DictionaryEntryDTO(type: .correction, original: "\\bk8s\\b", replacement: "Kubernetes",
                               caseSensitive: false, isRegex: true, isEnabled: false, ctcMinSimilarity: nil, source: .manual),
        ],
        snippets: [
            SnippetDTO(trigger: "my address", replacement: "Musterstraße 1, 12345 Berlin", caseSensitive: false, isEnabled: true),
            SnippetDTO(trigger: "sig", replacement: "Best regards\n{{DATE}}", caseSensitive: true, isEnabled: false),
        ],
        promptActions: [
            PromptActionDTO(localId: "0B1C2D3E-4F50-6172-8394-A5B6C7D8E9F0", name: "Fix Grammar",
                            prompt: "Fix the grammar.", icon: "sparkles", isEnabled: true, providerType: nil,
                            cloudModel: nil, temperatureModeRaw: "inheritProviderSetting", temperatureValue: nil,
                            targetActionPluginId: nil),
        ],
        profiles: [
            ProfileDTO(name: "Slack", isEnabled: true, priority: 0, bundleIdentifiers: ["com.tinyspeck.slackmacgap"],
                       urlPatterns: [], inputLanguage: "en", translationEnabled: nil, translationTargetLanguage: nil,
                       selectedTask: nil, engineOverride: nil, cloudModelOverride: nil,
                       promptActionId: "0B1C2D3E-4F50-6172-8394-A5B6C7D8E9F0", memoryEnabled: false,
                       outputFormat: nil, hotkey: nil, inlineCommandsEnabled: false, autoEnterEnabled: true),
        ],
        hotkeys: [
            "hybridHotkeys": [hotkey],
            "pttHotkeys": [UnifiedHotkey(keyCode: 0xFFFF, modifierFlags: 1_572_864, isFn: false)],
        ],
        plugins: [
            PluginDTO(id: "com.typewhisper.deepgram", name: "Deepgram", version: "1.2.0", wasEnabled: true),
            PluginDTO(id: "com.example.community", name: "Community Plugin", version: "0.3.1", wasEnabled: false),
        ],
        history: [
            HistoryEntryDTO(
                timestamp: date("2026-12-04T08:15:30Z"),
                rawText: "hello world",
                finalText: "Hello, world.",
                appName: "Mail",
                appBundleIdentifier: "com.apple.mail",
                appURL: nil,
                durationSeconds: 2.5,
                language: "en",
                engineUsed: "parakeet",
                modelUsed: "parakeet-tdt-0.6b-v3",
                pipelineSteps: ["Dictionary", "Workflow"],
                llmUsage: HistoryLLMUsage(entries: [
                    .init(providerId: "com.typewhisper.groq", providerName: "Groq", model: "llama-3.3-70b-versatile",
                          requestCount: 1, inputTokens: 120, outputTokens: 30),
                ])
            ),
            HistoryEntryDTO(
                timestamp: date("2026-12-03T17:00:05Z"),
                rawText: "check the docs",
                finalText: "Check the docs.",
                appName: "Safari",
                appBundleIdentifier: "com.apple.Safari",
                appURL: "https://docs.example.com/page",
                durationSeconds: 1.25,
                language: nil,
                engineUsed: "whisper",
                modelUsed: nil,
                pipelineSteps: []
            ),
            HistoryEntryDTO(
                timestamp: date("2020-01-01T00:00:00Z"),
                rawText: "an old one",
                finalText: "An old one.",
                appName: nil,
                appBundleIdentifier: nil,
                appURL: nil,
                durationSeconds: 1,
                language: "en",
                engineUsed: "parakeet",
                modelUsed: nil,
                pipelineSteps: []
            ),
        ],
        updateChannel: "release-candidate",
        preferences: PreferencesDTO(
            selectedLanguage: "de",
            selectedTask: "transcribe",
            showMenuBarIcon: false,
            audioDuckingEnabled: true,
            audioDuckingLevel: 0.3,
            soundFeedbackEnabled: true,
            soundFeedbackVolume: 0.8,
            soundRecordingStarted: "bundled:recording_start",
            soundTranscriptionSuccess: "none",
            soundError: "system:Glass",
            indicatorTheme: "dark",
            preserveClipboard: true,
            terminalAppBundleIdentifiers: ["com.googlecode.iterm2"],
            transcriptionNumberNormalizationEnabled: true,
            transcriptionNumberNormalizationMinimumValue: 100,
            mediaPauseEnabled: false,
            transcribeShortQuietClipsAggressively: false,
            microphoneBoostEnabled: true,
            microphoneGainMode: "manual",
            microphoneManualGainDB: 9,
            cancellationBehavior: "singleEscape",
            dictationRecoveryHedgeThresholdSeconds: 4,
            dictationRecoveryRetentionDays: 7,
            recorderOutputFormat: "m4a",
            recorderTrackMode: "separate"
        )
    )
}

// MARK: - Main

let arguments = CommandLine.arguments
guard arguments.count == 3, ["write", "check"].contains(arguments[1]) else {
    FileHandle.standardError.write("usage: swift mac_backup.swift write|check <file>\n".data(using: .utf8)!)
    exit(2)
}
let url = URL(fileURLWithPath: arguments[2])

if arguments[1] == "write" {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
    encoder.dateEncodingStrategy = .iso8601
    try encoder.encode(fixture()).write(to: url, options: .atomic)
} else {
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .iso8601
    let backup: SettingsBackup
    do {
        backup = try decoder.decode(SettingsBackup.self, from: Data(contentsOf: url))
    } catch {
        print("The file is not a valid TypeWhisper settings backup: \(error)")
        exit(1)
    }
    print("schemaVersion \(backup.schemaVersion), appVersion \(backup.appVersion), exportedAt \(backup.exportedAt)")
    print("workflows \(backup.workflows.map(\.name))")
    print("dictionaryEntries \(backup.dictionaryEntries.map(\.original))")
    print("snippets \(backup.snippets.map(\.trigger))")
    print("promptActions \(backup.promptActions.count), profiles \(backup.profiles.count), hotkeys \(backup.hotkeys.count)")
    print("plugins \(backup.plugins.map(\.id))")
    print("history \(backup.history.count): \(backup.history.map(\.finalText))")
    print("updateChannel \(backup.updateChannel ?? "nil")")
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    print("preferences \(String(decoding: try encoder.encode(backup.preferences), as: UTF8.self))")
}

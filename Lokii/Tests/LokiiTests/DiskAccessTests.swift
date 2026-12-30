import XCTest
@testable import LokiiAppLib

final class DiskAccessTests: XCTestCase {
    private let home = "/Users/tester"

    func testIsUnderBlockedProtectedFolderRespectsFDAAndPerFolderGrants() {
        let entries = [
            FfiFolderAccessEntry(kind: .desktop, path: "\(home)/Desktop", status: .notDetermined),
            FfiFolderAccessEntry(kind: .documents, path: "\(home)/Documents", status: .denied),
            FfiFolderAccessEntry(kind: .downloads, path: "\(home)/Downloads", status: .granted),
        ]

        // FDA enabled unblocks everything
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Desktop/note.txt",
            hasFullDiskAccess: true,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Library/Mail/V10",
            hasFullDiskAccess: true,
            folderAccessEntries: entries,
            homeDirectory: home
        ))

        // Without FDA: granted Downloads is unblocked, Desktop/Documents/FDA-only stay blocked
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Downloads",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Downloads/Work/spec.pdf",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertTrue(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Desktop",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertTrue(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Documents/Secret",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertTrue(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Library/Containers/com.example/Data",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/Projects/lokii",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        // Tilde input and boundary safety
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "~/Downloads/file.zip",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "\(home)/DesktopBackup",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        // macOS Data volume alias must match the same protection rules as /Users/...
        XCTAssertTrue(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "/System/Volumes/Data\(home)/Desktop/secret.txt",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
        XCTAssertFalse(PreferencesViewModel.isUnderBlockedProtectedFolder(
            "/System/Volumes/Data\(home)/Downloads/spec.pdf",
            hasFullDiskAccess: false,
            folderAccessEntries: entries,
            homeDirectory: home
        ))
    }

    func testDiagnosticIndividuallyGrantableFolderDetection() {
        XCTAssertTrue(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("~/Desktop", homeDirectory: home))
        XCTAssertTrue(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("~/Documents/", homeDirectory: home))
        XCTAssertTrue(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("/Users/tester/Downloads", homeDirectory: home))
        XCTAssertTrue(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("/System/Volumes/Data\(home)/Downloads", homeDirectory: home))
        XCTAssertFalse(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("\(home)/Projects/Desktop", homeDirectory: home))
        XCTAssertFalse(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("~/Library/Mail", homeDirectory: home))
        XCTAssertFalse(IndexPathDiagnosticSection.isIndividuallyGrantableFolder("~/Pictures", homeDirectory: home))
    }

    func testShouldOpenFilesAndFoldersFallbackMatrix() {
        XCTAssertTrue(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .notDetermined,
            resolvedStatus: .notDetermined
        ))
        XCTAssertTrue(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .denied,
            resolvedStatus: .notDetermined
        ))
        XCTAssertFalse(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .denied,
            resolvedStatus: .denied
        ))
        XCTAssertFalse(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .granted,
            resolvedStatus: .granted
        ))
        XCTAssertFalse(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .granted,
            resolvedStatus: .notDetermined
        ))
        XCTAssertFalse(PreferencesViewModel.shouldOpenFilesAndFoldersFallback(
            requestResult: .notDetermined,
            resolvedStatus: .granted
        ))
    }

    func testInputMonitoringPrivacyStatusAndAttentionDerivation() {
        XCTAssertEqual(
            InputMonitoringPrivacyStatus.resolve(isGranted: true, usesDoubleTapShortcut: false),
            .granted
        )
        XCTAssertEqual(
            InputMonitoringPrivacyStatus.resolve(isGranted: true, usesDoubleTapShortcut: true),
            .granted
        )
        XCTAssertEqual(
            InputMonitoringPrivacyStatus.resolve(isGranted: false, usesDoubleTapShortcut: true),
            .requiredMissing
        )
        XCTAssertEqual(
            InputMonitoringPrivacyStatus.resolve(isGranted: false, usesDoubleTapShortcut: false),
            .optionalMissing
        )

        XCTAssertFalse(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: true,
            inputMonitoringStatus: .granted
        ))
        XCTAssertFalse(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: true,
            inputMonitoringStatus: .optionalMissing
        ))
        XCTAssertTrue(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: true,
            inputMonitoringStatus: .requiredMissing
        ))
        XCTAssertTrue(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: false,
            inputMonitoringStatus: .granted
        ))
        XCTAssertTrue(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: false,
            inputMonitoringStatus: .optionalMissing
        ))
        XCTAssertTrue(InputMonitoringPrivacyStatus.needsPrivacyAttention(
            hasFullDiskAccess: false,
            inputMonitoringStatus: .requiredMissing
        ))
    }

    func testPrivacyPaneAutoExpandIndividualFoldersPolicy() {
        XCTAssertFalse(PreferencesPrivacyPane.shouldAutoExpandIndividualFolders(entries: []))

        let untouched = [
            FfiFolderAccessEntry(kind: .desktop, path: "\(home)/Desktop", status: .notDetermined),
            FfiFolderAccessEntry(kind: .documents, path: "\(home)/Documents", status: .notDetermined),
            FfiFolderAccessEntry(kind: .downloads, path: "\(home)/Downloads", status: .notDetermined),
        ]
        XCTAssertFalse(PreferencesPrivacyPane.shouldAutoExpandIndividualFolders(entries: untouched))

        let withGrant = [
            FfiFolderAccessEntry(kind: .desktop, path: "\(home)/Desktop", status: .notDetermined),
            FfiFolderAccessEntry(kind: .documents, path: "\(home)/Documents", status: .granted),
            FfiFolderAccessEntry(kind: .downloads, path: "\(home)/Downloads", status: .notDetermined),
        ]
        XCTAssertTrue(PreferencesPrivacyPane.shouldAutoExpandIndividualFolders(entries: withGrant))

        let withDenied = [
            FfiFolderAccessEntry(kind: .desktop, path: "\(home)/Desktop", status: .denied),
            FfiFolderAccessEntry(kind: .documents, path: "\(home)/Documents", status: .notDetermined),
            FfiFolderAccessEntry(kind: .downloads, path: "\(home)/Downloads", status: .notDetermined),
        ]
        XCTAssertTrue(PreferencesPrivacyPane.shouldAutoExpandIndividualFolders(entries: withDenied))

        let allGranted = [
            FfiFolderAccessEntry(kind: .desktop, path: "\(home)/Desktop", status: .granted),
            FfiFolderAccessEntry(kind: .documents, path: "\(home)/Documents", status: .granted),
            FfiFolderAccessEntry(kind: .downloads, path: "\(home)/Downloads", status: .granted),
        ]
        XCTAssertFalse(PreferencesPrivacyPane.allIndividualFoldersGranted(entries: []))
        XCTAssertFalse(PreferencesPrivacyPane.allIndividualFoldersGranted(entries: untouched))
        XCTAssertFalse(PreferencesPrivacyPane.allIndividualFoldersGranted(entries: withGrant))
        XCTAssertFalse(PreferencesPrivacyPane.allIndividualFoldersGranted(entries: withDenied))
        XCTAssertTrue(PreferencesPrivacyPane.allIndividualFoldersGranted(entries: allGranted))
    }

    func testPrivacyPaneInputMonitoringPollingPolicyAndLocalizationKeys() throws {
        XCTAssertTrue(PreferencesPrivacyPane.shouldPollInputMonitoring(for: .requiredMissing))
        XCTAssertFalse(PreferencesPrivacyPane.shouldPollInputMonitoring(for: .optionalMissing))
        XCTAssertFalse(PreferencesPrivacyPane.shouldPollInputMonitoring(for: .granted))

        let requiredKeys = [
            "prefs.privacy.fileAccess.section",
            "prefs.privacy.shortcuts.section",
            "prefs.privacy.status.missingWithFolders.description",
            "prefs.privacy.openSettingsShort",
            "prefs.privacy.folders.disclosureTitle",
            "prefs.privacy.folders.summary",
            "prefs.privacy.folders.grantedCount",
            "prefs.privacy.folders.manageInSettings",
            "prefs.privacy.inputMonitoring.status.optional.compact",
        ]
        for localePath in [
            "Lokii/Lokii/Resources/zh-Hans.lproj/Localizable.strings",
            "Lokii/Lokii/Resources/en.lproj/Localizable.strings",
        ] {
            let content = try TestFixture.readRepoFile(localePath)
            for key in requiredKeys {
                XCTAssertTrue(content.contains("\"\(key)\""), "\(localePath) 缺少 \(key)")
            }
        }
    }
}

import BackgroundTasks
import Foundation
import UIKit
import UserNotifications

/// The service the system callbacks (background refresh, push) reach. The app sets it
/// at launch and whenever it switches between the live service and the demo.
@MainActor
final class AppServices {
    static let shared = AppServices()
    var service: (any BirdsongService)?
}

/// Background refresh: iOS wakes the app now and then, and the app syncs for a few
/// seconds so the inbox is fresh when it opens.
enum BackgroundSync {
    static let refreshID = "work.chang.birdsong.ios.refresh"

    /// Must run before the app finishes launching.
    @MainActor
    static func register() {
        BGTaskScheduler.shared.register(forTaskWithIdentifier: refreshID, using: nil) { task in
            let box = TaskBox(task: task)
            schedule()
            let work = Task {
                let service = await MainActor.run { AppServices.shared.service }
                let ok = await service?.refreshInBackground() ?? false
                box.task.setTaskCompleted(success: ok)
            }
            task.expirationHandler = { work.cancel() }
        }
    }

    /// Asks for the next refresh, not earlier than 15 minutes from now.
    static func schedule() {
        let request = BGAppRefreshTaskRequest(identifier: refreshID)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            // Not available in the simulator or when Background App Refresh is off.
        }
    }
}

/// `BGTask` is not `Sendable`; the system allows completing it from any thread.
private struct TaskBox: @unchecked Sendable {
    let task: BGTask
}

/// Push: the relay wakes the app with a silent notification when a frame waits for
/// it. The app gives the APNs token to the Rust core, which hands it to the relay.
/// Sending pushes is the relay's job.
@MainActor
enum PushRegistration {
    /// Asks for permission to show alerts, then registers for remote notifications.
    /// Silent wake-ups work even when the person declines alerts.
    static func request() {
        Task {
            _ = try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge, .sound])
            UIApplication.shared.registerForRemoteNotifications()
        }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        Task { @MainActor in
            await AppServices.shared.service?.registerPushToken(deviceToken)
        }
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        // No push in the simulator or without the entitlement; background refresh still works.
    }

    func application(_ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]) async
        -> UIBackgroundFetchResult {
        guard let service = AppServices.shared.service else { return .noData }
        return await service.refreshInBackground() ? .newData : .noData
    }
}

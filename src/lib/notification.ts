import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import type { NewMailEvent } from "../types";

export async function showNewMailNotification(event: NewMailEvent): Promise<void> {
  let granted = await isPermissionGranted();
  if (!granted) {
    const permission = await requestPermission();
    granted = permission === "granted";
  }
  if (!granted) {
    throw new Error("系统通知权限未开启，请在系统设置中允许 Email Notice 发送通知。");
  }
  sendNotification({ title: event.title, body: event.body });
}

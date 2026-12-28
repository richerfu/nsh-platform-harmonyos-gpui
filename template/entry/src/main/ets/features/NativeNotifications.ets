import { common, Want } from "@kit.AbilityKit";
import notification from "@ohos.notificationManager";
import wantAgent from "@ohos.app.ability.wantAgent";
import preferences from "@ohos.data.preferences";
import { NotificationReply, NotificationsDriver } from "../core/NshRuntimeTypes";

export { NotificationReply };

const pendingByContext: Map<common.UIAbilityContext, string[]> = new Map();
const pendingByAbility: Map<string, string[]> = new Map();
const instancesByContext: Map<common.UIAbilityContext, NativeNotifications[]> = new Map();
const instancesByAbility: Map<string, NativeNotifications[]> = new Map();

function pickReceiver(list: NativeNotifications[] | undefined): NativeNotifications | undefined {
  if (!list || list.length === 0) {
    return undefined;
  }
  for (let i = list.length - 1; i >= 0; i--) {
    if (list[i].hasListener()) {
      return list[i];
    }
  }
  return list[list.length - 1];
}

function enqueuePending<K>(map: Map<K, string[]>, key: K, name: string): void {
  const queued = map.get(key) ?? [];
  queued.push(name);
  map.set(key, queued);
}

/** Extract and forward notification taps from EntryAbility.onCreate / onNewWant. */
export function onNotificationWant(want: Want, context?: common.UIAbilityContext): boolean {
  const direct = want.parameters?.["nsh.notification"];
  const alt = want.parameters?.["nshNotificationPayload"];
  let name = typeof direct === "string" ? direct : typeof alt === "string" ? alt : undefined;
  if (name === undefined && typeof want.uri === "string" && want.uri.startsWith("gpui-notification://")) {
    const rest = want.uri.slice("gpui-notification://".length);
    if (rest.length > 0) {
      try {
        name = decodeURIComponent(rest);
      } catch {
        name = rest;
      }
    }
  }
  if (name === undefined || name.length === 0) {
    return false;
  }
  if (context !== undefined) {
    const target = pickReceiver(instancesByContext.get(context));
    if (target) {
      target.deliver(name);
    } else {
      enqueuePending(pendingByContext, context, name);
    }
    try {
      context.eventHub.emit("nsh.notificationPress");
    } catch {}
    return true;
  }
  const ability = want.abilityName ?? "";
  const target = pickReceiver(instancesByAbility.get(ability));
  if (target) {
    target.deliver(name);
  } else {
    enqueuePending(pendingByAbility, ability, name);
  }
  return true;
}

export class NativeNotifications implements NotificationsDriver {
  private readonly context: common.UIAbilityContext;
  private readonly abilityName: string;
  private readonly settings: preferences.Preferences;
  private listener?: (reply: NotificationReply) => void;
  private work: Promise<void> = Promise.resolve();
  private cancelAllGen: number = 0;
  private cancelledNames: Map<string, number> = new Map();

  constructor(context: common.UIAbilityContext) {
    this.context = context;
    this.abilityName = context.abilityInfo?.name ?? "";
    this.settings = preferences.getPreferencesSync(context, { name: "nsh-notifications" });
    const ctxList = instancesByContext.get(context) ?? [];
    ctxList.push(this);
    instancesByContext.set(context, ctxList);
    const nameList = instancesByAbility.get(this.abilityName) ?? [];
    nameList.push(this);
    instancesByAbility.set(this.abilityName, nameList);
  }

  hasListener(): boolean {
    return this.listener !== undefined;
  }

  deliver(name: string): void {
    if (this.listener) {
      this.listener({ pressed: name });
    } else {
      enqueuePending(pendingByContext, this.context, name);
    }
  }

  async permission(ask: boolean): Promise<NotificationReply> {
    if (await notification.isNotificationEnabled()) {
      return { permission: "granted" };
    }
    if (ask) {
      this.settings.putSync("asked", true);
      await this.settings.flush();
      try {
        await notification.requestEnableNotification(this.context);
      } catch {}
    }
    return {
      permission: (await notification.isNotificationEnabled())
        ? "granted"
        : this.settings.getSync("asked", false)
          ? "denied"
          : "default",
    };
  }

  private enqueue<T>(task: () => Promise<T>): Promise<T> {
    const run = this.work.then(task, task);
    this.work = run.then(
      (): void => {},
      (): void => {},
    );
    return run;
  }

  async show(
    name: string,
    title: string,
    body: string,
    silent: boolean = false,
  ): Promise<NotificationReply> {
    const startAllGen = this.cancelAllGen;
    const startNameGen = this.cancelledNames.get(name) ?? 0;
    return this.enqueue(async (): Promise<NotificationReply> => {
      if (this.cancelAllGen !== startAllGen || (this.cancelledNames.get(name) ?? 0) !== startNameGen) {
        return { shown: false };
      }
      const id = this.id(name);
      const agent = await wantAgent.getWantAgent({
        wants: [
          {
            bundleName: this.context.abilityInfo.bundleName,
            abilityName: this.context.abilityInfo.name,
            parameters: { "nsh.notification": name },
          },
        ],
        operationType: wantAgent.OperationType.START_ABILITY,
        requestCode: id,
        wantAgentFlags: [wantAgent.WantAgentFlags.UPDATE_PRESENT_FLAG],
      });
      if (this.cancelAllGen !== startAllGen || (this.cancelledNames.get(name) ?? 0) !== startNameGen) {
        return { shown: false };
      }
      const safeTitle = title.length > 0 ? title : "\u200B";
      const safeBody = body.length > 0 ? body : "\u200B";
      await notification.publish({
        id,
        label: name,
        notificationSlotType: silent
          ? notification.SlotType.OTHER_TYPES
          : notification.SlotType.SERVICE_INFORMATION,
        content: {
          notificationContentType: notification.ContentType.NOTIFICATION_CONTENT_BASIC_TEXT,
          normal: { title: safeTitle, text: safeBody },
        },
        wantAgent: agent,
      });
      return { shown: true };
    });
  }

  private id(name: string): number {
    const key = `id:${name}`;
    const old = this.settings.getSync(key, 0) as number;
    if (old) {
      return old;
    }
    const id = (this.settings.getSync("next", 0) as number) + 1;
    this.settings.putSync(key, id);
    this.settings.putSync("next", id);
    this.settings.flush();
    return id;
  }

  async cancel(name: string): Promise<void> {
    this.cancelledNames.set(name, (this.cancelledNames.get(name) ?? 0) + 1);
    return this.enqueue(async (): Promise<void> => {
      await notification.cancel(this.id(name), name);
    });
  }

  async cancelAll(): Promise<void> {
    this.cancelAllGen += 1;
    return this.enqueue(async (): Promise<void> => {
      await notification.cancelAll();
    });
  }

  async badge(count: number): Promise<void> {
    await notification.setBadgeNumber(count);
  }

  listen(listener?: (reply: NotificationReply) => void): void {
    this.listener = listener;
    if (listener) {
      const ctxQueued = pendingByContext.get(this.context) ?? [];
      pendingByContext.delete(this.context);
      for (let i = 0; i < ctxQueued.length; i++) {
        listener({ pressed: ctxQueued[i] });
      }
      const nameQueued = pendingByAbility.get(this.abilityName) ?? [];
      pendingByAbility.delete(this.abilityName);
      for (let i = 0; i < nameQueued.length; i++) {
        listener({ pressed: nameQueued[i] });
      }
    }
  }

  close(): void {
    this.listener = undefined;
    const ctxList = instancesByContext.get(this.context);
    if (ctxList) {
      const idx = ctxList.indexOf(this);
      if (idx >= 0) {
        ctxList.splice(idx, 1);
      }
      if (ctxList.length === 0) {
        instancesByContext.delete(this.context);
        pendingByContext.delete(this.context);
      }
    }
    const nameList = instancesByAbility.get(this.abilityName);
    if (nameList) {
      const idx = nameList.indexOf(this);
      if (idx >= 0) {
        nameList.splice(idx, 1);
      }
      if (nameList.length === 0) {
        instancesByAbility.delete(this.abilityName);
      }
    }
  }
}

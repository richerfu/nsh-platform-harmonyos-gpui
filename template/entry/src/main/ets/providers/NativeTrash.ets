import { common } from "@kit.AbilityKit";
import { fileUri } from "@kit.CoreFileKit";
import { getPlatformProviders } from "./PlatformProviders";

export async function moveToTrash(context: common.UIAbilityContext, path: string): Promise<string> {
  const uri = path.includes("://") ? path : fileUri.getUriFromPath(path);
  const trashed = await getPlatformProviders().trash.moveToTrash(context, uri, path) ?? "";
  if (trashed.startsWith("file://")) {
    try {
      return new fileUri.FileUri(trashed).path;
    } catch {}
  }
  return trashed;
}

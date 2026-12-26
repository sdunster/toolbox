import { useState } from "react";

export interface PendingAttachment {
  id: string;
  filename: string;
  status: "uploading" | "done" | "error";
  key?: string;
}

/**
 * The files chosen to go with an email, each uploaded to storage as soon as it
 * is chosen. `requestUpload` asks the API where to put one, for whichever
 * ticket (or new ticket) the form is about.
 */
export function useAttachments(
  requestUpload: (
    filename: string,
    contentType: string,
  ) => Promise<{ key: string; uploadUrl: string }>,
) {
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);

  async function upload(file: File) {
    const id = `${file.name}-${Date.now()}-${Math.random()}`;
    const settle = (result: Partial<PendingAttachment>) =>
      setAttachments((prev) =>
        prev.map((a) => (a.id === id ? { ...a, ...result } : a)),
      );
    setAttachments((prev) => [
      ...prev,
      { id, filename: file.name, status: "uploading" },
    ]);
    try {
      const contentType = file.type || "application/octet-stream";
      const { key, uploadUrl } = await requestUpload(file.name, contentType);
      const res = await fetch(uploadUrl, {
        method: "PUT",
        headers: { "Content-Type": contentType },
        body: file,
      });
      if (!res.ok) throw new Error(`Upload failed: HTTP ${res.status}`);
      settle({ status: "done", key });
    } catch {
      settle({ status: "error" });
    }
  }

  return {
    attachments,
    add: (files: FileList | null) => {
      for (const file of Array.from(files ?? [])) void upload(file);
    },
    remove: (id: string) =>
      setAttachments((prev) => prev.filter((a) => a.id !== id)),
    clear: () => setAttachments([]),
    /** Whether the email can go: one that failed must be removed first, so
     * that nothing is sent without a file its sender thinks is with it. */
    ready: attachments.every((a) => a.status === "done"),
    keys: attachments.flatMap((a) => (a.key ? [a.key] : [])),
  };
}

export type Attachments = ReturnType<typeof useAttachments>;

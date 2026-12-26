import type { Attachments } from "./useAttachments";

/** Choosing the files to go with an email, and how each upload is going. */
export function AttachmentPicker({ files }: { files: Attachments }) {
  return (
    <div className="flex flex-col gap-2">
      <label className="text-sm text-ink-muted">
        Attach files (10 MB in all)
        <input
          type="file"
          multiple
          className="mt-1 block w-full text-sm text-ink"
          onChange={(e) => {
            files.add(e.target.files);
            e.target.value = "";
          }}
        />
      </label>
      {files.attachments.length > 0 && (
        <ul className="flex flex-col gap-1 text-sm">
          {files.attachments.map((a) => (
            <li key={a.id} className="flex items-center gap-2 text-ink-muted">
              <span>{a.filename}</span>
              <span>
                {a.status === "uploading" && "uploading…"}
                {a.status === "done" && "uploaded"}
                {a.status === "error" && (
                  <span className="text-red-600 dark:text-red-400">
                    upload failed: remove it to send without it
                  </span>
                )}
              </span>
              <button
                type="button"
                className="cursor-pointer text-xs underline"
                onClick={() => files.remove(a.id)}
              >
                Remove
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

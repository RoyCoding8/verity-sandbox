import type { ExtensionToastItem } from "../api/tauri";
import {
  AlertIcon,
  CloseIcon,
  InfoIcon,
  XCircleIcon,
} from "./Icons";
import "./ExtensionToastLayer.css";

export type { ExtensionToastItem };

export interface ExtensionToastLayerProps {
  toasts: readonly ExtensionToastItem[];
  onDismissToast: (id: string) => void;
}

function ToastLevelIcon({ level }: { readonly level: ExtensionToastItem["notifyType"] }) {
  switch (level) {
    case "error":
      return <XCircleIcon size={16} className="etl-toast-icon" />;
    case "warning":
      return <AlertIcon size={16} className="etl-toast-icon" />;
    case "info":
      return <InfoIcon size={16} className="etl-toast-icon" />;
    default: {
      const _exhaustive: never = level;
      return _exhaustive;
    }
  }
}

export function ExtensionToastLayer({
  toasts,
  onDismissToast,
}: ExtensionToastLayerProps) {
  if (toasts.length === 0) {
    return null;
  }

  return (
    <div
      className="etl-toast-stack"
      aria-live="polite"
      aria-relevant="additions removals"
    >
      {toasts.map((toast) => (
        <div
          key={toast.id}
          className={`etl-toast etl-toast--${toast.notifyType}`}
          role={toast.notifyType === "error" ? "alert" : "status"}
        >
          <div className="etl-toast-body">
            <ToastLevelIcon level={toast.notifyType} />
            <span className="etl-toast-message">{toast.message}</span>
          </div>
          <button
            type="button"
            className="etl-toast-dismiss"
            aria-label="Dismiss notification"
            onClick={() => onDismissToast(toast.id)}
          >
            <CloseIcon size={14} />
          </button>
        </div>
      ))}
    </div>
  );
}

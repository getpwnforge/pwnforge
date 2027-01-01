export type StatusVariant = "default" | "info" | "success" | "warning" | "danger"

export const statusBorder: Record<StatusVariant, string> = {
  default: "border-border-strong",
  info: "border-info/45",
  success: "border-success/45",
  warning: "border-warning/45",
  danger: "border-danger/45",
}

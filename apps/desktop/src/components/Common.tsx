/** Small presentational pieces shared across the shell. */
import type { ReactNode } from "react";

export function Section({
  title,
  actions,
  className,
  children,
}: {
  title: string;
  actions?: ReactNode;
  /** Extra classes for the section element. */
  className?: string;
  children: ReactNode;
}) {
  return (
    <section className={`section${className ? ` ${className}` : ""}`}>
      <header className="section-head">
        <h2>{title}</h2>
        {actions}
      </header>
      {children}
    </section>
  );
}

export function ErrorBanner({
  message,
  hint,
  title = "Something went wrong",
  onDismiss,
}: {
  message: string;
  hint?: string | null;
  /** Heading; neutral by default. */
  title?: string;
  onDismiss: () => void;
}) {
  return (
    <div className="banner banner-error" role="alert">
      <div>
        <strong>{title}</strong>
        <p>{message}</p>
        {hint ? <p className="hint">{hint}</p> : null}
      </div>
      <button type="button" onClick={onDismiss} aria-label="Dismiss error">
        Dismiss
      </button>
    </div>
  );
}

export function InfoLine({ text }: { text: string }) {
  return (
    <p className="info-line" role="status">
      {text}
    </p>
  );
}

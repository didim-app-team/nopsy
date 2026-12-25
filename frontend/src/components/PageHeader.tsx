import type { ReactNode } from "react";

export function PageHeader({
  title,
  description,
  meta,
  actions,
}: {
  title: string;
  description?: ReactNode;
  meta?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <header className="page-header">
      <div>
        <h2>{title}</h2>
        {description && <p className="muted">{description}</p>}
      </div>
      {(meta || actions) && (
        <div className="page-header-side">
          {meta && <span className="page-meta">{meta}</span>}
          {actions && <div className="btn-group">{actions}</div>}
        </div>
      )}
    </header>
  );
}

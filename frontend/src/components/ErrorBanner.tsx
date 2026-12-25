import { ApiClientError } from "../api/client";

export function ErrorBanner({
  error,
  onDismiss,
}: {
  error: unknown;
  onDismiss?: () => void;
}) {
  if (!error) {
    return null;
  }
  const apiErr = error instanceof ApiClientError ? error : null;
  const title = apiErr ? `[${apiErr.status} ${apiErr.code}] ${apiErr.message}` : String(error);
  const details = apiErr ? apiErr.details : [];

  return (
    <div role="alert" className="banner banner-error">
      <div className="banner-header">
        <strong>{title}</strong>
        {onDismiss && (
          <button type="button" className="btn-ghost" onClick={onDismiss}>
            닫기
          </button>
        )}
      </div>
      {details.length > 0 && (
        <ul className="banner-details">
          {details.map((d, idx) => (
            <li key={idx}>{d}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

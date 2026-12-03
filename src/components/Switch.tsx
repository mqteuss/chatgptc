interface SwitchProps {
  id: string;
  checked: boolean;
  disabled?: boolean;
  ariaLabel?: string;
  onChange: (next: boolean) => void;
}

export function Switch({
  id,
  checked,
  disabled = false,
  ariaLabel,
  onChange,
}: SwitchProps) {
  return (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      className={checked ? "cg-switch cg-switch--checked" : "cg-switch"}
      onClick={() => onChange(!checked)}
    >
      <span className="cg-switch__thumb" aria-hidden="true" />
    </button>
  );
}

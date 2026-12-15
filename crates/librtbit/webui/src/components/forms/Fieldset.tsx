import { ReactNode } from "react";

export const Fieldset = ({
  children,
  label,
  className,
}: {
  children: ReactNode;
  label?: string;
  help?: string;
  className?: string;
}) => {
  return (
    <fieldset className={`mb-4 min-w-0 ${className ?? ""}`}>
      {label && (
        <legend className="text-xs font-semibold uppercase tracking-wide text-tertiary mb-1">
          {label}
        </legend>
      )}
      {children}
    </fieldset>
  );
};

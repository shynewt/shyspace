import { ArrowLeft } from "lucide-react";
import type { ReactNode } from "react";
import { IconButton } from "../../ui";

/** The title of a screen behind the first one, with the way back. */
export function SetupHeader({
  title,
  subtitle,
  backLabel,
  onBack,
}: {
  title: string;
  subtitle: ReactNode;
  backLabel: string;
  onBack: () => void;
}) {
  return (
    <div className="flex items-start gap-2">
      <IconButton label={backLabel} icon={<ArrowLeft size={16} />} onClick={onBack} className="-ml-1.5" />
      <div>
        <h1 className="text-lg leading-7 font-semibold tracking-tight">{title}</h1>
        <p className="text-sm leading-relaxed text-muted">{subtitle}</p>
      </div>
    </div>
  );
}

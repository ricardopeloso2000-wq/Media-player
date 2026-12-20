import { useId, useState, type ReactNode } from 'react';
import { ChevronDown } from 'lucide-react';

export interface CollapsibleSectionProps {
  title: ReactNode;
  icon?: ReactNode;
  summary?: ReactNode;
  count?: number | string;
  badge?: ReactNode;
  headerAction?: ReactNode;
  open?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean) => void;
  variant?: 'card' | 'nested';
  className?: string;
  bodyClassName?: string;
  children: ReactNode;
}

export function CollapsibleSection({
  title,
  icon,
  summary,
  count,
  badge,
  headerAction,
  open,
  defaultOpen = false,
  onOpenChange,
  variant = 'card',
  className = '',
  bodyClassName,
  children,
}: CollapsibleSectionProps) {
  const [internalOpen, setInternalOpen] = useState(defaultOpen);
  const contentId = useId();
  const isControlled = open !== undefined;
  const isOpen = isControlled ? open : internalOpen;
  const isNested = variant === 'nested';

  const handleToggle = () => {
    const next = !isOpen;
    if (!isControlled) {
      setInternalOpen(next);
    }
    onOpenChange?.(next);
  };

  const containerClasses = isNested
    ? 'rounded-lg border border-white/8 bg-black/25'
    : 'rounded-xl border border-white/10 bg-white/[0.03]';

  const headerPadding = isNested ? 'px-2 py-1.5' : 'px-2.5 py-2';
  const bodyDivider = isNested ? 'border-t border-white/8' : 'border-t border-white/10';
  const defaultBodyPadding = isNested ? 'px-2 py-1.5' : 'px-2.5 py-2';
  const titleTextClass = isNested
    ? 'text-[10px] font-semibold text-zinc-200'
    : 'text-xs font-medium text-zinc-200';
  const hasSummary = summary !== undefined && summary !== null && summary !== '';

  return (
    <section className={`${containerClasses} ${className}`.trim()}>
      <div className={`flex items-center justify-between gap-2 ${headerPadding}`}>
        <button
          type="button"
          aria-expanded={isOpen}
          aria-controls={contentId}
          onClick={handleToggle}
          className="group flex min-w-0 flex-1 items-center gap-1.5 text-left"
        >
          {icon && <span className="flex shrink-0 items-center">{icon}</span>}
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5">
              <span className={`truncate group-hover:text-white ${titleTextClass}`}>
                {title}
              </span>
              {badge && <span className="flex shrink-0 items-center">{badge}</span>}
              {count !== undefined && (
                <span className="shrink-0 rounded bg-white/10 px-1.5 py-0.5 font-mono text-[9px] font-medium text-zinc-300">
                  {count}
                </span>
              )}
            </div>
            {hasSummary && (
              <div className="truncate text-[10px] font-normal leading-tight text-zinc-400">
                {summary}
              </div>
            )}
          </div>
          <ChevronDown
            className={`h-3.5 w-3.5 shrink-0 text-zinc-400 transition-transform duration-150 group-hover:text-zinc-200 ${
              isOpen ? 'rotate-180' : ''
            }`}
          />
        </button>

        {headerAction && (
          <div
            className="flex shrink-0 items-center gap-1"
            onClick={(e) => e.stopPropagation()}
          >
            {headerAction}
          </div>
        )}
      </div>

      {isOpen && (
        <div
          id={contentId}
          className={`${bodyDivider} ${bodyClassName ?? defaultBodyPadding}`.trim()}
        >
          {children}
        </div>
      )}
    </section>
  );
}

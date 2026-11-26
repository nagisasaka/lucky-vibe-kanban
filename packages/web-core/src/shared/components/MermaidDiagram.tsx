import { useTranslation } from 'react-i18next';
import { useEffect, useState } from 'react';

interface MermaidDiagramProps {
  chart: string;
  theme: 'light' | 'dark';
}

type DiagramResult = MermaidDiagramProps &
  ({ svg: string } | { error: string });

// Serialize all mermaid operations to avoid concurrent render/initialize races
let mermaidQueue: Promise<void> = Promise.resolve();
let initializedTheme: string | null = null;
let nextRenderId = 0;

export function MermaidDiagram({ chart, theme }: MermaidDiagramProps) {
  const { t } = useTranslation('common');
  const [result, setResult] = useState<DiagramResult>();
  const current =
    result?.chart === chart && result.theme === theme ? result : null;

  useEffect(() => {
    let cancelled = false;

    mermaidQueue = mermaidQueue.then(async () => {
      if (cancelled) return;

      try {
        const { default: mermaid } = await import('mermaid');
        if (cancelled) return;
        const mermaidTheme = theme === 'dark' ? 'dark' : 'default';

        if (initializedTheme !== mermaidTheme) {
          mermaid.initialize({
            startOnLoad: false,
            theme: mermaidTheme,
            securityLevel: 'strict',
            secure: [
              ...(mermaid.mermaidAPI.defaultConfig.secure ?? []),
              'dompurifyConfig',
            ],
            suppressErrorRendering: true,
          });
          initializedTheme = mermaidTheme;
        }

        const maxTextSize = mermaid.mermaidAPI.defaultConfig.maxTextSize;
        if (maxTextSize !== undefined && chart.length > maxTextSize) {
          throw new RangeError(
            `Maximum diagram size is ${maxTextSize} characters.`
          );
        }
        const { svg } = await mermaid.render(
          `lvk-mermaid-${++nextRenderId}`,
          chart
        );

        if (!cancelled) setResult({ chart, theme, svg });
      } catch (err) {
        if (!cancelled) {
          setResult({
            chart,
            theme,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
    });

    return () => {
      cancelled = true;
    };
  }, [chart, theme]);

  if (current && 'error' in current) {
    return (
      <div className="rounded-sm border border-error/20 bg-error/5 p-base">
        <p className="text-xs text-error mb-2 break-words">
          {t('markdownEditor.diagramError')} {current.error}
        </p>
        <pre className="text-xs text-low max-h-96 overflow-auto">
          <code>{chart}</code>
        </pre>
      </div>
    );
  }

  if (!current) {
    return (
      <div className="flex items-center justify-center p-base text-low text-sm">
        {t('markdownEditor.diagramLoading')}
      </div>
    );
  }

  return (
    <div
      className="my-3 flex min-w-0 max-w-full justify-center overflow-auto [&>svg]:h-auto [&>svg]:max-w-full"
      dangerouslySetInnerHTML={{ __html: current.svg }}
    />
  );
}

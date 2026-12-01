import { useEffect, useState } from 'react';
import type { InspectorTabId } from './lib/inspector.ts';
import {
  detectInitialWindowLabel,
  floatplayBridge,
  isTauriRuntime,
  resolveWindowLabel,
  type DesktopBridgeSnapshot,
  type WindowLabel,
} from './lib/ipc.ts';
import { InspectorPopover } from './views/InspectorPopover.tsx';
import { PlayerOverlay } from './views/PlayerOverlay.tsx';

export function App() {
  const [windowLabel, setWindowLabel] = useState<WindowLabel>(() =>
    detectInitialWindowLabel(),
  );
  const [snapshot, setSnapshot] = useState<DesktopBridgeSnapshot>(() =>
    floatplayBridge.getSnapshot(),
  );
  const [previewTab, setPreviewTab] = useState<InspectorTabId | undefined>(undefined);

  useEffect(() => {
    const unsubscribe = floatplayBridge.subscribe(setSnapshot);
    void floatplayBridge.start();
    void resolveWindowLabel().then(setWindowLabel);
    return () => {
      unsubscribe();
    };
  }, []);

  if (windowLabel === 'inspector') {
    return (
      <div className="h-screen w-screen bg-transparent p-0.5">
        <InspectorPopover
          bridge={floatplayBridge}
          snapshot={snapshot}
          standaloneWindow
        />
      </div>
    );
  }

  const showBrowserInspectorDrawer = !isTauriRuntime() && snapshot.inspectorOpen;

  return (
    <div className="relative flex h-screen w-screen items-stretch bg-transparent">
      <div className="relative min-w-0 flex-1 bg-transparent">
        <PlayerOverlay
          bridge={floatplayBridge}
          snapshot={snapshot}
          onOpenInspectorTab={(tab) => setPreviewTab(tab)}
        />
      </div>

      {/* In standalone Vite browser mode, dock Inspector cleanly beside the overlay */}
      {showBrowserInspectorDrawer && (
        <div className="z-40 flex shrink-0 items-center bg-transparent p-2">
          <InspectorPopover
            bridge={floatplayBridge}
            snapshot={snapshot}
            initialTab={previewTab}
            onClose={() => void floatplayBridge.toggleInspector(false)}
          />
        </div>
      )}
    </div>
  );
}

export default App;

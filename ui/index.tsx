import { defineModule } from '@geode/ui';
import ComputerSettings from './ComputerSettings';

export default defineModule({
  settings: [
    {
      id: 'settings',
      title: 'Settings',
      description: 'Stop hotkey, allowed display, Geode auto-minimize, and Windows helper status.',
      icon: 'cpu',
      chrome: 'section',
      entry: 'computer.settings',
    },
  ],
  entries: {
    'computer.settings': {
      component: ComputerSettings,
      source: ['ui/ComputerSettings.tsx', 'ui/store.ts', 'ui/computer.css'],
      description: 'Windows Computer Use settings and helper runtime status.',
    },
  },
  styles: ['ui/computer.css'],
});

import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';

export default defineConfig({
  site: 'https://picha.makalila.dev',
  integrations: [
    starlight({
      title: 'Picha',
      description: 'Import, prepare and upload photos and videos to Immich, from a GNOME desktop.',
      logo: { src: './src/assets/picha.svg', alt: '' },
      locales: { root: { label: 'English', lang: 'en-GB' } },
      social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/ardenn/picha' }],
      editLink: undefined,
      customCss: ['./src/styles/picha.css'],
      sidebar: [
        { label: 'Start', items: ['install', 'connect'] },
        {
          label: 'From card to Immich',
          items: ['guides/import', 'guides/times', 'guides/locations', 'guides/upload'],
        },
        { label: 'More', items: ['guides/gopro', 'reference/command-line', 'reference/settings'] },
      ],
    }),
  ],
});

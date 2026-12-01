import type { ResourceLanguage } from 'i18next';

type Catalog = {
  locale: string;
  name: string;
  translations: ResourceLanguage;
};

export const catalogs = Object.values(
  import.meta.glob<Catalog>('./locales/*.json', {
    eager: true,
    import: 'default',
  })
);

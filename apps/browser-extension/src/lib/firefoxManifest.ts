export const FIREFOX_AMO_GECKO_ID = 'floatplay@floatplay.app';
export const FIREFOX_MIN_VERSION = '142.0';

function asPlainRecord(value: unknown): Record<string, unknown> {
  if (typeof value === 'object' && value !== null && !Array.isArray(value)) {
    return { ...(value as Record<string, unknown>) };
  }
  return {};
}

export function transformManifestForFirefox(
  source: Record<string, unknown>,
): Record<string, unknown> {
  const existingSettings = asPlainRecord(source.browser_specific_settings);
  const existingGecko = asPlainRecord(existingSettings.gecko);
  const existingDataCollection = asPlainRecord(existingGecko.data_collection_permissions);
  const existingGeckoAndroid = asPlainRecord(existingSettings.gecko_android);

  const geckoId =
    typeof existingGecko.id === 'string' && existingGecko.id.trim().length > 0
      ? existingGecko.id
      : FIREFOX_AMO_GECKO_ID;

  const minVersion =
    typeof existingGecko.strict_min_version === 'string' &&
    existingGecko.strict_min_version.trim().length > 0
      ? existingGecko.strict_min_version
      : FIREFOX_MIN_VERSION;

  const dataCollectionPermissions: Record<string, unknown> = {
    ...existingDataCollection,
    required: Array.isArray(existingDataCollection.required)
      ? existingDataCollection.required
      : ['none'],
  };

  const gecko: Record<string, unknown> = {
    ...existingGecko,
    id: geckoId,
    strict_min_version: minVersion,
    data_collection_permissions: dataCollectionPermissions,
  };

  const androidMinVersion =
    typeof existingGeckoAndroid.strict_min_version === 'string' &&
    existingGeckoAndroid.strict_min_version.trim().length > 0
      ? existingGeckoAndroid.strict_min_version
      : minVersion;

  const geckoAndroid: Record<string, unknown> = {
    ...existingGeckoAndroid,
    strict_min_version: androidMinVersion,
  };

  return {
    ...source,
    browser_specific_settings: {
      ...existingSettings,
      gecko,
      gecko_android: geckoAndroid,
    },
    background: {
      scripts: ['background.js'],
      type: 'module',
    },
  };
}

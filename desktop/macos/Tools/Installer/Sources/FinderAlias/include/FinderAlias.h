#pragma once
#include <CoreFoundation/CoreFoundation.h>

// Finder's backgroundImageAlias requires an AliasRecord, not a URL bookmark.
CFDataRef _Nullable E1CreateBackgroundAlias(const char * _Nonnull path) CF_RETURNS_RETAINED;
bool E1AliasMatches(CFDataRef _Nonnull data, const char * _Nonnull path);

#include "FinderAlias.h"
#include <CoreServices/CoreServices.h>
#include <sys/stat.h>

// Only the packaging helper needs this legacy Finder interchange format.
// The upstream alias builder embeds a fixed misspelled background path.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
CFDataRef E1CreateBackgroundAlias(const char *path) {
    FSRef ref;
    AliasHandle alias = NULL;
    if (FSPathMakeRef((const UInt8 *)path, &ref, NULL) != noErr ||
        FSNewAliasMinimal(&ref, &alias) != noErr || !alias) return NULL;
    CFDataRef result = CFDataCreate(NULL, (const UInt8 *)*alias, GetAliasSize(alias));
    DisposeHandle((Handle)alias);
    return result;
}

bool E1AliasMatches(CFDataRef data, const char *path) {
    CFDataRef bookmark = CFURLCreateBookmarkDataFromAliasRecord(NULL, data);
    if (!bookmark) return false;
    CFURLRef url = CFURLCreateByResolvingBookmarkData(NULL, bookmark,
        kCFURLBookmarkResolutionWithoutUIMask | kCFURLBookmarkResolutionWithoutMountingMask,
        NULL, NULL, NULL, NULL);
    CFRelease(bookmark);
    if (!url) return false;
    UInt8 actual[PATH_MAX];
    struct stat found, expected;
    bool ok = CFURLGetFileSystemRepresentation(url, true, actual, sizeof(actual)) &&
        stat((const char *)actual, &found) == 0 && stat(path, &expected) == 0 &&
        found.st_dev == expected.st_dev && found.st_ino == expected.st_ino;
    CFRelease(url);
    return ok;
}
#pragma clang diagnostic pop

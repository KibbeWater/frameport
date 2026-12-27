package dev.frameport.bridge.core;

import java.util.List;

/**
 * A scene provider that a loaded mod declares.
 *
 * @param interfaceVersion the version of the Java interfaces it was built for
 * @param api the versions of its own data format that it reads
 */
public record SceneProviderInfo(String provider, int interfaceVersion, List<Integer> api, String mod, String version) {
}

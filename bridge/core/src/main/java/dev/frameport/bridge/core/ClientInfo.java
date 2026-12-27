package dev.frameport.bridge.core;

import java.util.List;

/** What the running client can do. {@code iris} and {@code sodium} are null when not installed. */
public record ClientInfo(String minecraft, String loader, String flashback, String bridge, String iris, String sodium,
		List<Encoder> encoders, int maxTextureSize, List<SceneProviderInfo> sceneProviders) {
}

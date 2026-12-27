package dev.frameport.bridge.core;

import java.util.List;

/**
 * What became of a job's scene.
 *
 * @param setupMs from the start of the provider until it was ready
 * @param blocks how many blocks the scene changed
 */
public record SceneReport(SceneProviderInfo provider, int providerApi, int assets, long setupMs, int blocks,
		int textures, List<String> warnings) {
}

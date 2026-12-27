package dev.frameport.bridge.core;

/**
 * Settings as the game really used them.
 *
 * @param warmupFrames frames that were rendered and thrown away before the first real one
 * @param shaderPack name of the shader pack that was drawing, or null
 */
public record Applied(int warmupFrames, boolean supersampling, String shaderPack) {
}

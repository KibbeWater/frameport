package dev.frameport.bridge.mod;

import net.fabricmc.loader.api.FabricLoader;

/** What Iris is doing. Read by reflection, because nothing here may depend on Iris. */
final class Shaders {
	private static final boolean PRESENT = FabricLoader.getInstance().isModLoaded("iris");

	private Shaders() {
	}

	/** Name of the shader pack that is drawing, or null. */
	static String active() {
		if (!PRESENT) {
			return null;
		}
		try {
			Class<?> api = Class.forName("net.irisshaders.iris.api.v0.IrisApi");
			if (!(boolean) api.getMethod("isShaderPackInUse").invoke(api.getMethod("getInstance").invoke(null))) {
				return null;
			}
		} catch (ReflectiveOperationException e) {
			BridgeClient.LOGGER.warn("Iris did not say whether shaders are on.", e);
			return null;
		}
		try {
			return (String) Class.forName("net.irisshaders.iris.Iris").getMethod("getCurrentPackName").invoke(null);
		} catch (ReflectiveOperationException e) {
			// Not part of the public interface.
			return "unknown";
		}
	}
}

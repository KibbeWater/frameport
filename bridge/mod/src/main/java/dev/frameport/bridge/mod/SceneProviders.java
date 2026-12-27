package dev.frameport.bridge.mod;

import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.core.SceneProviderInfo;
import dev.frameport.bridge.core.SceneRequest;
import dev.frameport.scene.api.SceneProvider;
import java.util.ArrayList;
import java.util.List;
import net.fabricmc.loader.api.FabricLoader;
import net.fabricmc.loader.api.metadata.CustomValue;
import net.fabricmc.loader.api.metadata.CustomValue.CvType;
import net.fabricmc.loader.api.metadata.ModMetadata;

/** Finds the mods that stage scenes. They are listed from their metadata, so none of their code runs before a job. */
final class SceneProviders {
	private static final String KEY = "frameport:scene";

	private SceneProviders() {
	}

	static List<SceneProviderInfo> list() {
		List<SceneProviderInfo> found = new ArrayList<>();
		for (var mod : FabricLoader.getInstance().getAllMods()) {
			ModMetadata metadata = mod.getMetadata();
			if (metadata.containsCustomValue(KEY)) {
				try {
					found.add(read(metadata));
				} catch (RuntimeException e) {
					BridgeClient.LOGGER.warn("The mod {} describes its scene provider in a way that cannot be read.",
							metadata.getId());
				}
			}
		}
		return List.copyOf(found);
	}

	private static SceneProviderInfo read(ModMetadata metadata) {
		CustomValue.CvObject json = metadata.getCustomValue(KEY).getAsObject();
		CustomValue versions = json.get("api");
		List<Integer> api = new ArrayList<>();
		if (versions.getType() == CvType.ARRAY) {
			versions.getAsArray().forEach(version -> api.add(version.getAsNumber().intValue()));
		} else {
			api.add(versions.getAsNumber().intValue());
		}
		return new SceneProviderInfo(json.get("provider").getAsString(), json.get("interface").getAsNumber().intValue(),
				List.copyOf(api), metadata.getId(), metadata.getVersion().getFriendlyString());
	}

	/** The one provider that can stage the scene. */
	static SceneProviderInfo find(SceneRequest scene) throws JobFailure {
		String name = scene.provider();
		List<SceneProviderInfo> found = list().stream().filter(p -> p.provider().equals(name)).toList();
		if (found.isEmpty()) {
			throw unsupported("No loaded mod offers the scene provider '" + name + "'.");
		}
		SceneProviderInfo provider = found.getFirst();
		if (found.size() > 1) {
			throw unsupported("The mods " + provider.mod() + " and " + found.get(1).mod()
					+ " both offer the scene provider '" + name + "'.");
		}
		if (provider.interfaceVersion() != SceneProvider.INTERFACE_VERSION) {
			throw unsupported("The mod " + provider.mod() + " was built for version " + provider.interfaceVersion()
					+ " of Frameport's scene interface. This Frameport has version " + SceneProvider.INTERFACE_VERSION
					+ ".");
		}
		if (!provider.api().contains(scene.providerApi())) {
			throw unsupported("The mod " + provider.mod() + " does not read version " + scene.providerApi()
					+ " of its scenes, only " + provider.api() + ".");
		}
		return provider;
	}

	/** Runs the provider's constructor. */
	static SceneProvider create(SceneProviderInfo provider) throws JobFailure {
		var entrypoints = FabricLoader.getInstance()
				.getEntrypointContainers(SceneProvider.ENTRYPOINT, SceneProvider.class).stream()
				.filter(e -> e.getProvider().getMetadata().getId().equals(provider.mod()))
				.toList();
		if (entrypoints.size() != 1) {
			throw unsupported("The mod " + provider.mod() + " must have exactly one entrypoint '"
					+ SceneProvider.ENTRYPOINT + "'.");
		}
		return entrypoints.getFirst().getEntrypoint();
	}

	private static JobFailure unsupported(String message) {
		return new JobFailure(FailureCode.SCENE_UNSUPPORTED, message);
	}
}

package dev.frameport.example;

import com.google.gson.JsonObject;
import com.mojang.brigadier.exceptions.CommandSyntaxException;
import dev.frameport.scene.api.Scene;
import dev.frameport.scene.api.SceneContext;
import dev.frameport.scene.api.SceneException;
import dev.frameport.scene.api.SceneProvider;
import java.io.IOException;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.commands.arguments.blocks.BlockStateParser;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;

/**
 * Stages a shot from two small text files.
 *
 * <ul>
 * <li>Asset {@code blocks}: one block per line, {@code x y z name[property=value]}.
 * <li>Asset {@code actors}: one figure per line, with tabs between the asset name of its skin, {@code slim} or
 * {@code wide}, and its path. See {@link Path#parse}.
 * <li>Option {@code actor_speed}: how fast the figures move. 1 if missing.
 * <li>Option {@code retain_replay_cast}: false hides recorded players. True if missing.
 * </ul>
 */
public final class ExampleProvider implements SceneProvider {
	@Override
	public Scene open(SceneContext context) throws SceneException, IOException {
		JsonObject options = context.options();
		double speed = options.has("actor_speed") ? options.get("actor_speed").getAsDouble() : 1;
		boolean keepPlayers = !options.has("retain_replay_cast") || options.get("retain_replay_cast").getAsBoolean();
		if (context.assets().containsKey("blocks")) {
			placeBlocks(context);
		}
		List<Figure> figures = context.assets().containsKey("actors") ? readFigures(context) : List.of();
		if (figures.isEmpty() && context.blocks().size() == 0) {
			context.warn("The scene is empty.");
		}
		return new ExampleScene(context, figures, speed, keepPlayers);
	}

	private static void placeBlocks(SceneContext context) throws SceneException, IOException {
		int number = 0;
		for (String line : Files.readAllLines(context.asset("blocks"))) {
			number++;
			if (line.isBlank()) {
				continue;
			}
			String[] parts = line.strip().split("\\s+", 4);
			try {
				BlockPos position = new BlockPos(Integer.parseInt(parts[0]), Integer.parseInt(parts[1]),
						Integer.parseInt(parts[2]));
				var block = BlockStateParser.parseForBlock(BuiltInRegistries.BLOCK, parts[3], false);
				context.blocks().set(position, block.blockState());
			} catch (IndexOutOfBoundsException | NumberFormatException | CommandSyntaxException e) {
				throw new SceneException("Line " + number + " of the asset 'blocks' is not a block.", e);
			}
		}
	}

	private static List<Figure> readFigures(SceneContext context) throws SceneException, IOException {
		List<Figure> figures = new ArrayList<>();
		int number = 0;
		for (String line : Files.readAllLines(context.asset("actors"))) {
			number++;
			if (line.isBlank()) {
				continue;
			}
			String[] fields = line.split("\t");
			try {
				figures.add(new Figure(context.textures().load(fields[0]), fields[1].equals("slim"),
						Path.parse(fields[2])));
			} catch (IllegalArgumentException | IndexOutOfBoundsException e) {
				throw new SceneException("Line " + number + " of the asset 'actors' is not a figure.", e);
			}
		}
		return figures;
	}
}

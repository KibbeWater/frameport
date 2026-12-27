package dev.frameport.example;

import java.util.ArrayList;
import java.util.List;

/** Where a figure is at which time. Depends on nothing but the time, so every frame rate shows the same movement. */
record Path(List<Key> keys) {
	/** {@code tick} counts from the start of the shot. */
	record Key(double tick, double x, double y, double z, double yaw) {
	}

	/** @param walked blocks covered on the ground until now */
	record Pose(double x, double y, double z, double yaw, double walked, double speed) {
	}

	/** Reads {@code tick,x,y,z,yaw;tick,x,y,z,yaw;…} in the order of time. */
	static Path parse(String text) {
		List<Key> keys = new ArrayList<>();
		for (String part : text.strip().split(";")) {
			String[] n = part.split(",");
			if (n.length != 5) {
				throw new IllegalArgumentException("a key needs five numbers");
			}
			Key key = new Key(Double.parseDouble(n[0]), Double.parseDouble(n[1]), Double.parseDouble(n[2]),
					Double.parseDouble(n[3]), Double.parseDouble(n[4]));
			if (!keys.isEmpty() && key.tick <= keys.getLast().tick) {
				throw new IllegalArgumentException("the keys are not in order");
			}
			keys.add(key);
		}
		return new Path(List.copyOf(keys));
	}

	Pose at(double tick) {
		double walked = 0;
		for (int i = 1; i < keys.size(); i++) {
			Key a = keys.get(i - 1);
			Key b = keys.get(i);
			double length = Math.hypot(b.x - a.x, b.z - a.z);
			if (tick < b.tick) {
				double f = Math.max(0, (tick - a.tick) / (b.tick - a.tick));
				double turn = Math.IEEEremainder(b.yaw - a.yaw, 360);
				double speed = tick < a.tick ? 0 : length / (b.tick - a.tick);
				return new Pose(a.x + (b.x - a.x) * f, a.y + (b.y - a.y) * f, a.z + (b.z - a.z) * f, a.yaw + turn * f,
						walked + length * f, speed);
			}
			walked += length;
		}
		Key last = keys.getLast();
		return new Pose(last.x, last.y, last.z, last.yaw, walked, 0);
	}
}

package dev.frameport.example;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import org.junit.jupiter.api.Test;

class PathTest {
	private final Path path = Path.parse("0,0,64,0,350;20,4,64,0,10;30,4,64,3,10");

	@Test
	void movesBetweenItsKeys() {
		Path.Pose pose = path.at(10);
		assertEquals(2, pose.x());
		assertEquals(360, pose.yaw());
		assertEquals(2, pose.walked());
		assertEquals(0.2, pose.speed(), 1e-9);
	}

	@Test
	void waitsBeforeAndAfter() {
		assertEquals(new Path.Pose(0, 64, 0, 350, 0, 0), path.at(-5));
		assertEquals(new Path.Pose(4, 64, 3, 10, 7, 0), path.at(99));
	}

	@Test
	void refusesOtherText() {
		assertThrows(IllegalArgumentException.class, () -> Path.parse("0,0,0,0"));
		assertThrows(IllegalArgumentException.class, () -> Path.parse("0,0,0,0,0;0,1,1,1,1"));
		assertThrows(IllegalArgumentException.class, () -> Path.parse("a,0,0,0,0"));
	}
}

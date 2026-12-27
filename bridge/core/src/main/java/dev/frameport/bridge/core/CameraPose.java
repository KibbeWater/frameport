package dev.frameport.bridge.core;

/** A viewer position with yaw and pitch in degrees. */
public record CameraPose(double x, double y, double z, float yaw, float pitch) {
}

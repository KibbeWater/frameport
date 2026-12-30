import { defineRailway, github, project, service } from "railway/iac";

export default defineRailway(() => {
  const coordinator = service("coordinator", {
    source: github("KibbeWater/frameport", { branch: "main" }),
    root: "/coordinator",
    build: { builder: "DOCKERFILE", watchPatterns: ["/coordinator/**"] },
    deploy: {
      healthcheckPath: "/healthz",
      healthcheckTimeout: 60,
      sleepApplication: true,
      restartPolicyType: "ON_FAILURE",
      restartPolicyMaxRetries: 3,
      limitOverride: { containers: { memoryBytes: 64 * 1024 * 1024 } },
    },
    replicas: { "europe-west4-drams3a": 1 },
  });

  return project("Frameport", {
    // Keep device enrollment and host overrides out of source control.
    variables: { managed: false },
    resources: [coordinator],
  });
});

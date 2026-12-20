import { Project } from "@opencode/core/project"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { ConflictError, InvalidRequestError, ProjectNotFoundError } from "@opencode/protocol/errors"

export const ProjectHandler = HttpApiBuilder.group(Api, "server.project", (handlers) =>
  handlers
    .handle("project.list", (ctx) => Project.Service.use((project) => project.list(ctx.query)))
    .handle("project.update", (ctx) =>
      Project.Service.use((project) =>
        project.update({ ...ctx.payload, projectID: ctx.params.projectID }).pipe(
          Effect.catchTags({
            "Project.NotFoundError": () =>
              new ProjectNotFoundError({
                projectID: ctx.params.projectID,
                message: `Project not found: ${ctx.params.projectID}`,
              }),
            "Project.InvalidCanonicalError": (error) =>
              new InvalidRequestError({
                field: "canonical",
                message: `Canonical path must be an existing directory: ${error.canonical}`,
              }),
            "Project.CanonicalConflictError": (error) =>
              new ConflictError({
                resource: error.projectID,
                message: `Canonical directory is already owned by project ${error.projectID}: ${error.canonical}`,
              }),
          }),
        ),
      ),
    ),
)

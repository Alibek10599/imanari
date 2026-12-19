imanari "0.1";

app counter {
  targets = [web];

  identity development {
    mode = local_dev;
  }

  entity Counter {
    owner_field = owner;

    field label {
      type = Text;
      min_length = 1;
      max_length = 60;
    }

    field owner {
      type = UUID;
    }

    field count {
      type = Int;
      default = 0;
    }

    field goal {
      type = Int;
    }

    field reached {
      type = Bool;
      default = false;
    }
  }

  action create_counter {
    kind = insert;
    entity = Counter;
    access = signed_in;

    input label {
      type = Text;
      min_length = 1;
      max_length = 60;
    }

    input goal {
      type = Int;
    }

    require positive_goal {
      check = @input.goal > 0;
      message = "The goal must be above zero.";
    }

    set = {
      label: @input.label,
      goal: @input.goal,
      owner: @actor.id,
    };
  }

  action list_counters {
    kind = list;
    entity = Counter;
    access = signed_in;
  }

  action add {
    kind = update;
    entity = Counter;
    access = signed_in;

    input id {
      type = UUID;
    }

    input revision {
      type = Int;
    }

    input by {
      type = Int;
    }

    require not_reached {
      check = !@record.reached;
      message = "This counter already reached its goal.";
    }

    require positive_step {
      check = @input.by > 0;
      message = "Add at least one.";
    }

    require within_goal {
      check = @record.count + @input.by <= @record.goal;
      message = "That would go past the goal.";
    }

    id = @input.id;
    expected_revision = @input.revision;
    set = {
      count: @record.count + @input.by,
      reached: @record.count + @input.by == @record.goal,
    };
  }

  screen counters {
    route = "/";
    title = "Counters";
    query = list_counters;

    form new_counter {
      submit = create_counter;

      input label {
        label = "Name";
        placeholder = "Push-ups";
      }

      input goal {
        label = "Goal";
      }
    }

    list all {
      source = @query.items;
      fields = [label, count, goal, reached];

      button add_one {
        label = "Add one";
        action = add;
        arguments = {
          id: @item.id,
          revision: @item.revision,
          by: 1,
        };
      }
    }
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7333;
    database = ".nari/app.db";
    request_limit_bytes = 65536;
    request_timeout_ms = 5000;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 3;
    window_seconds = 60;
    backoff_ms = [100, 500, 2000];
    after_exhaustion = stop;
  }

  repair local_candidate {
    mode = isolated;
    max_attempts = 0;
    editable_actions = [];
    automatic_release = false;
  }
}

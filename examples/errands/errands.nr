imanari "0.1";

app errands {
  targets = [web, ios, android];

  identity development {
    mode = local_dev;
  }

  entity Errand {
    owner_field = owner;

    field title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    field priority {
      type = Int;
      default = 1;
    }

    field urgent {
      type = Bool;
      default = false;
    }

    field done {
      type = Bool;
      default = false;
    }

    field owner {
      type = UUID;
    }
  }

  action add_errand {
    kind = insert;
    entity = Errand;
    access = signed_in;

    input title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    input priority {
      type = Int;
    }

    input urgent {
      type = Bool;
    }

    require sensible_priority {
      check = @input.priority >= 1 && @input.priority <= 5;
      message = "Priority must be between 1 and 5.";
    }

    set = {
      title: @input.title,
      priority: @input.priority,
      urgent: @input.urgent,
      owner: @actor.id,
    };
  }

  action finish {
    kind = update;
    entity = Errand;
    access = signed_in;

    input id {
      type = UUID;
    }

    input revision {
      type = Int;
    }

    id = @input.id;
    expected_revision = @input.revision;
    set = { done: true };
  }

  action list_errands {
    kind = list;
    entity = Errand;
    access = signed_in;
  }

  screen errands {
    route = "/";
    title = "Errands";
    query = list_errands;

    form new_errand {
      submit = add_errand;

      input title {
        label = "Errand";
        placeholder = "Pick up the parcel";
      }

      input priority {
        label = "Priority";
        placeholder = "1 to 5";
      }

      input urgent {
        label = "Urgent";
      }
    }

    list all {
      source = @query.items;
      fields = [title, priority, urgent, done];

      button finish {
        label = "Done";
        action = finish;
        arguments = {
          id: @item.id,
          revision: @item.revision,
        };
      }
    }
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7338;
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

  mobile clients {
    contract_version = 1;
    min_client_version = 1;

    offline add_errand {
      max_queued = 50;
      max_age_seconds = 86400;
      on_conflict = discard;
    }

    offline finish {
      max_queued = 50;
      max_age_seconds = 86400;
      on_conflict = discard;
    }

    cache list_errands {
      max_age_seconds = 86400;
    }
  }
}

#!/usr/bin/env bash
set -euo pipefail
cd /Users/andrew/Documents/code/inference-mesh
source .venv-ansible/bin/activate
export ANSIBLE_CONFIG=ansible/ansible.cfg
ansible-playbook -i ansible/inventory.yml ansible/playbooks/central-stack.yml "$@"
